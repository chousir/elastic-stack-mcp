# 接上真實叢集

確認真實叢集的索引、時間欄位、mapping 與資料量，調整 `es-mcp/config/protocols.yaml` 與 `pipelines/`。

> 不要把 `es-mcp/scripts/dev.sh e2e` 或 `es-mcp/tests/e2e.rs` 指向真實叢集：e2e 會刪除並重建索引與 index template。

## 1. 唯讀 API key

```
POST /_security/api_key
{
  "name": "es-mcp-read",
  "expiration": "90d",
  "role_descriptors": { "es_mcp_read": {
    "cluster": [],
    "indices": [{ "names": ["alert-rollover-*","http-rollover-*","mail-rollover-*","sip-rollover-*","ike-rollover-*"],
                  "privileges": ["read", "view_index_metadata"] }]
  }}
}
```

不需要任何 cluster 權限（已在 ES 9.4.2 實測：可執行 ES|QL，也能取消自己的 async 查詢）。回應中的 `encoded` 存成 `es-api-key`。
CA 取自 ECK Secret `<cluster>-es-http-certs-public` 的 `ca.crt`。兩者放法見 [download.md](../download.md)，權限邊界用 `scripts/verify-offline.sh` 驗證。

以下指令共用：

```bash
ES=https://<es-host>:9200
printf 'Authorization: ApiKey %s\n' "$(cat ~/.config/es-mcp/es-api-key)" > /tmp/es-auth && chmod 600 /tmp/es-auth
q() { curl -sS --cacert ~/.config/es-mcp/ca.crt -H @/tmp/es-auth "$ES/$1"; }
```

## 2. 叢集與索引

```bash
q '' ; q _license
q '_cat/indices/alert-rollover-*,http-rollover-*,mail-rollover-*,sip-rollover-*,ike-rollover-*?v&s=index&h=index,docs.count,store.size,creation.date.string'
```

- 版本 9.4.2，`license.type` 是 `basic`。
- 5 個 pattern 都有索引。命名不同時改 `protocols.yaml` 的 `index_pattern`（單一本地 pattern，小寫英數字與 `- _ .`，結尾可加 `*`），
  同步修改 API key 的 `names` 與 `pipelines/` 中的 `FROM`。
- 記下每個 pattern 每天的筆數與大小，第 5 節會用到。

## 3. 時間欄位

```bash
q 'alert-rollover-*/_field_caps?fields=@timestamp,timestamp'
```

| 結果 | 處理 |
| :--- | :--- |
| `@timestamp` 是 `date` 且有值 | 不用改 |
| 只有 `timestamp` 是 `date` | `protocols.yaml` 改 `time_field: "timestamp"`，並替換 `pipelines/` 中的 `@timestamp` |

`get_field_catalog` 出現「近 7 天內找不到有資料的索引」警告，表示 `time_field` 設錯。

## 4. mapping 與實際值

```bash
for p in alert http mail sip ike; do q "$p-rollover-*/_field_caps?fields=*&include_empty_fields=false" > fieldcaps-$p.json; done
q 'http-rollover-*/_mapping/field/http.url*,http.http_user_agent*'
```

比對以下項目，結果反映到 `protocols.yaml` 與 `pipelines/`：

| 項目 | 要找的情況 | 處理 |
| :--- | :--- | :--- |
| 欄位是否存在 | pipeline 或 `summary_fields`、`top_fields`、`entity_fields` 用到的欄位不存在 | 刪除或改名（工具會略過不存在的欄位，但資訊會缺漏） |
| text 或 keyword | `http.url`、`http.http_user_agent` 是否有 `.keyword` | pipeline 的比對寫法 |
| `ignore_above` | keyword 的 `ignore_above: 256` | 超過長度的值不在 `.keyword` 中；在 pipeline 註明或調高 template |
| 型別衝突 | 同一欄位在不同索引型別不同（ES\|QL 報 `ambiguities`） | 修正 index template 並等 rollover；過渡期用 `TO_STRING()` |
| `correlation_keys` | 5 個協定是否都有 `flow_id`、`community_id` | 沒有的協定不會被 `correlate_by_flow` 查詢 |
| `entity_fields.email` | 值是否含 `<>` | 兩種寫法工具都會比對，確認欄位存在即可 |

實際值用 `inspect_field_values`（`time_range: "7d"`）確認，例如 `alert.action`、`alert.severity`、mail 的 `event_type`（是否只有 `smtp`，需要時更新 `event_types`）。
`drop_by_default` 加入單筆很大的欄位（`payload`、`packet`、`http.http_response_body`、`files`）。

## 5. 驗證 pipeline 的 ES|QL

啟動 HTTP 模式的 es-mcp 後執行，列出失敗與 0 筆的查詢：

```python
# 用法：python3 -I run_esql_blocks.py <mcp_url> <token 檔> <repo>/pipelines
import json, pathlib, sys, urllib.request
url, token, root = sys.argv[1], pathlib.Path(sys.argv[2]).read_text().strip(), sys.argv[3]
for md in sorted(pathlib.Path(root).rglob("*.md")):
    for block in md.read_text().split("```esql\n")[1:]:
        q = "\n".join(l.strip() for l in block.split("```")[0].splitlines()).strip()
        body = {"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": "run_guarded_esql", "arguments": {"query": q, "time_range": "24h", "max_rows": 5}}}
        req = urllib.request.Request(url, json.dumps(body).encode(), {
            "Authorization": f"Bearer {token}", "Content-Type": "application/json",
            "Accept": "application/json, text/event-stream"})
        r = json.load(urllib.request.urlopen(req))["result"]
        text = r["content"][0]["text"]
        status = "FAIL" if r.get("isError") else ("EMPTY" if "回傳 0 列" in text else "ok")
        print(f"{status:5} {md.relative_to(root)}: {q.splitlines()[0][:60]}")
        if status == "FAIL":
            print("      ", text[:300])
```

FAIL：依錯誤訊息修正欄位或型別。EMPTY：改 `7d` 重跑；仍為 0 筆時，確認是條件值不符，還是環境本來就沒有這類事件。

## 6. 依資料量調整 `limits`

以 `time_range: "7d"` 執行 pipeline 的總覽查詢與 `pivot_entity_summary`，看稽核 log（stderr，`target=audit`）的 `elapsed_ms`：

| 觀察 | 調整 |
| :--- | :--- |
| 7 天 STATS 常超過 10 秒 | `stats_max_window` 降到 `3d`，或 `query_timeout_secs` 提高到 30（上限 120） |
| 明細很快且常需要更長範圍 | `raw_max_window` 放寬到 `48h` |
| ES thread pool 有 rejected（`_cat/thread_pool/esql*,search?v`） | 調降 `max_concurrent_queries`；replicas × 此值 = 總併發 |
| 常出現「輸出已截斷」 | 調整 `cell_max_chars`、`default_rows`、`max_columns`、`max_output_chars`（30000 字元約 10K～15K tokens） |
| 常未指定時間 | `default_raw_window`、`default_stats_window` |

## 7. 部署與連線

修改 `es-mcp/kustomization.yaml` 與 `es-mcp/k8s/*.yaml` 中標示 `CHANGE` 的值（namespace、registry、ECK 叢集與 CA Secret、client Pod label、`ES_MCP_ALLOWED_HOSTS`），
`kubectl kustomize es-mcp` 確認後 `kubectl apply -k es-mcp`。

```bash
kubectl -n soc logs deploy/es-mcp | head -3     # 啟動訊息含 protocols 與 time_field
```

接著執行 `scripts/verify-offline.sh`（含 `--mcp-url`），再依 [clients/](../clients/) 設定各 client。
