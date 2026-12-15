# 真實環境調整流程（airgap）

es-mcp 與 soc-skills 目前是依 Suricata 8 EVE 的預設輸出與測試資料撰寫的。這份文件列出接上真實叢集時，要確認哪些事、改哪些檔案、怎麼驗證。

> ⚠️ **不要把 `scripts/dev.sh e2e` 或 `tests/e2e.rs` 指向真實叢集。** e2e 測試會刪除並重建 `*-rollover-000001` 索引與 index template，只能用在它自己啟動的測試 ES。

---

## 0. 帶進 airgap 的東西

下載與安裝見 [download.md](../download.md)，部署與離線建置見根目錄 [README.md](../README.md) 的「airgap 安裝流程」。

---

## 1. 叢集基本資訊

在 Kibana Dev Tools 執行，每一步的結果都記到第 9 節的紀錄表。

```
GET /
GET _license
GET _cat/indices/alert-rollover-*,http-rollover-*,mail-rollover-*,sip-rollover-*,ike-rollover-*?v&s=index&h=index,docs.count,store.size,creation.date.string
GET _alias/*-rollover*
```

確認以下幾點：

- 版本是 9.4.2，`license.type` 是 `basic`。
- 5 個 pattern 都找得到索引。如果實際命名不同（例如 `suricata-alert-*`），要改 `protocols.yaml` 的 `index_pattern`。
  - 只能填單一個本地 pattern：小寫英數字與 `- _ .`，結尾可加 `*`。
  - 改了 pattern 之後，skills 中所有 `FROM` 也要一起改。
  - ES role 的 `names` 也要一起改。
- 記下每個 pattern 每天大約新增多少筆、佔多少空間。第 6 節調整上限時會用到。

---

## 2. 時間欄位

```
GET alert-rollover-*/_field_caps?fields=@timestamp,timestamp,event.created
GET alert-rollover-*/_search?size=1&sort=@timestamp:desc&_source=@timestamp,timestamp
```

| 結果 | 處理方式 |
| :--- | :--- |
| `@timestamp` 是 `date` 型別，而且有值 | 不用改 |
| 只有 `timestamp` 是 `date` | `protocols.yaml` 改成 `time_field: "timestamp"`，並把 skills 中所有 `@timestamp` 一起改掉（見第 5 節的 grep 指令） |
| 兩個都存在 | 選 ingest pipeline 實際寫入、而且是 `date` 型別的那一個 |

**判斷依據：** 如果 `get_field_catalog` 的輸出出現「近 7 天內找不到有資料的索引」警告，就代表 `time_field` 設錯了。

---

## 3. 匯出實際 mapping

先建立一把只讀的 API key（權限同第 7 節），然後用它匯出 5 個協定的欄位清單：

```bash
ES=https://<es-host>:9200; KEY=<唯讀 API key>; CA=--cacert ./ca.crt
for p in alert http mail sip ike; do
  curl -s $CA -H "Authorization: ApiKey $KEY" \
    "$ES/$p-rollover-*/_field_caps?fields=*&include_empty_fields=false" > fieldcaps-$p.json
  curl -s $CA -H "Authorization: ApiKey $KEY" -H 'Content-Type: application/json' \
    "$ES/$p-rollover-*/_search?size=3&sort=@timestamp:desc" > sample-$p.json
done
```

用以下 Python 把每個協定整理成一份表格。執行時用 `python3 -I`，不要在下載檔所在的目錄執行。

```python
import json, sys
for p in ["alert", "http", "mail", "sip", "ike"]:
    caps = json.load(open(f"fieldcaps-{p}.json"))["fields"]
    print(f"\n## {p}")
    for name, types in sorted(caps.items()):
        if name.startswith("_") or set(types) == {"object"}:
            continue
        t = ",".join(k for k in types if k != "object")
        agg = all(v.get("aggregatable") for v in types.values())
        flag = "  ⚠️型別衝突" if len(types) > 1 else ""
        print(f"{name}\t{t}\t{'agg' if agg else 'no-agg'}{flag}")
```

接著用這份表格比對下列 4 項：

| 檢查項目 | 要找的情況 | 要改的檔案 |
| :--- | :--- | :--- |
| 欄位是否存在 | skills 提到的欄位在 mapping 中找不到，例如 `in_iface`、`host`、`alert.metadata.*`、`email.subject` | `soc-data-catalog/references/*.md`：刪除或改名 |
| text 或 keyword | `http.url`、`http.http_user_agent`、`email.subject` 是 `text` 還是 `keyword`，有沒有 `.keyword` 子欄位 | references 的型別欄；`soc-esql-patterns` 的語法第 9 點與範本中的 `.keyword` |
| 型別衝突 | 同一欄位在不同索引的型別不同（⚠️），ES\|QL 會回 `Cannot use field … due to ambiguities` | 修正 index template 並等 rollover；過渡期在 skill 中註明，必要時用 `TO_STRING()` 轉型 |
| 數值或字串 | `sip.code`、`alert.severity`、`ike.exchange_type`、`dest_port` 的型別 | references 與範本的比較寫法，例如 `"401"` 或 `401` |

**另外要檢查 keyword 的 `ignore_above`：**

```
GET http-rollover-*/_mapping/field/http.url*,http.http_user_agent*
```

如果 `ignore_above: 256`，超過 256 字元的 URL **不會出現在 keyword 欄位**，`http.url.keyword` 會是 null。這會讓 webshell、長 query string 的範本漏抓，要在 skill 中註明，或調高 template 的 `ignore_above`。

---

## 4. 實際欄位值

這一步要讓 es-mcp 連上真實 ES，透過工具查詢，同時也驗證了連線（啟動方式見第 7 節）。

| 協定 | 要查的欄位（`inspect_field_values`，`time_range: "7d"`） | 用途 |
| :--- | :--- | :--- |
| alert | `event_type`、`alert.action`、`alert.severity`、`alert.category`、`app_proto` | 範本中的 `"allowed"`、`severity <= 2` 是否成立 |
| http | `http.http_method`、`http.status`、`http.hostname` | |
| mail | `event_type` | 是否只有 `smtp`，還是也有 pop3、imap（更新 `event_types`） |
| sip | `sip.method`、`sip.code` | |
| ike | `ike.version_major`、`ike.exchange_type`、`ike.alg_enc`、`ike.alg_hash` | 演算法名稱的實際寫法，例如 `3DES` 或 `TripleDES` |

把查到的實際值填回 `soc-data-catalog/references/<協定>.md` 的「判讀要點」。

---

## 5. 修改 skills

```bash
cd soc-skills
grep -rn '@timestamp' --include=*.md .   # 時間欄位改名時
grep -rn 'http.url.keyword\|\.keyword' --include=*.md .
```

1. `soc-data-catalog/references/*.md`：依第 3、4 節更新欄位表。不存在的欄位直接刪除，不要保留。
2. `soc-esql-patterns/references/patterns.md`：替換欄位與比較值。
3. `ecs-vs-eve.md` 與 `es-mcp/config/protocols.yaml` 的 `ecs_aliases` 要一起改。右欄的欄位必須真的存在。
4. `soc-alert-triage/references/triage-queries.md` 與 `soc-protocol-hunting/references/*.md`：同樣替換欄位與比較值，
   並把範例值換成本單位的：內部網段（`10.0.0.0/8`…）、公司網域（`corp.example`）、國際冠碼（SIP）、
   IKE 演算法的實際寫法（先 `inspect_field_values` 看 `ike.alg_enc`、`ike.alg_dh`）。
5. `soc-alert-triage/references/false-positive-guide.md` 的「本單位清單」填入弱點掃描主機與監控系統；沒填之前模型不能用這一類排除誤報。
6. 所有 `SKILL.md` 的 `metadata.status` 從 `draft` 改成 `stable`，並遞增 `version`。

**關聯工具的欄位設定（`protocols.yaml`）：** `correlate_by_flow` 與 `pivot_entity_summary` 用的欄位也要依第 3 節的 mapping 調整。
欄位不存在時工具會自動略過（不會出錯），但該顯示的資訊就不會出現，所以要逐一確認：

| 設定 | 用途 | 確認方式 |
| :--- | :--- | :--- |
| `protocols.<p>.correlation_keys` | 有 `flow_id`／`community_id` 的協定才會被 `correlate_by_flow` 查詢 | 確認 5 個協定的索引都有這兩個欄位 |
| `protocols.<p>.summary_fields` | 時間軸每筆事件顯示的欄位 | 欄位存在、內容長度適中（不要放 body、payload 這類大欄位） |
| `protocols.<p>.top_fields` | pivot 的 Top 值欄位（每協定最多 2 個，每個是一個查詢） | 欄位存在、值的種類有意義（例如規則名稱、網站） |
| `entity_fields.<type>` | pivot 比對的欄位（ip、domain、email、sid） | 欄位存在；email 欄位的值是否含 `<>`（兩種寫法工具都會比對） |

改完後用 `pivot_entity_summary` 查一個已知的 IP 與網域，確認「比對欄位」一行列出的協定與欄位符合預期。

**驗證範本（對真實資料，唯讀）：** 先啟動第 7 節的 es-mcp，再執行下面的腳本，逐一執行所有 `esql` 區塊，列出失敗與 0 筆的範本。

```python
# run_patterns.py：用法 python3 -I run_patterns.py <mcp_url> <token> <skills_dir>
import json, pathlib, sys, urllib.request
url, token, root = sys.argv[1:4]
for md in sorted(pathlib.Path(root).rglob("*.md")):
    for block in md.read_text().split("```esql\n")[1:]:
        q = block.split("```")[0].strip()
        body = {"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": "run_guarded_esql",
                           "arguments": {"query": q, "time_range": "24h", "max_rows": 5}}}
        req = urllib.request.Request(url, json.dumps(body).encode(), {
            "Authorization": f"Bearer {token}", "Content-Type": "application/json",
            "Accept": "application/json, text/event-stream"})
        r = json.load(urllib.request.urlopen(req))["result"]
        text = r["content"][0]["text"]
        status = "FAIL" if r.get("isError") else ("EMPTY" if "回傳 0 列" in text else "ok")
        print(f"{status:5} {md.name}: {q.splitlines()[0][:60]} … {q.splitlines()[-1][:40]}")
        if status == "FAIL":
            print("      ", text[:300])
```

| 狀態 | 處理方式 |
| :--- | :--- |
| FAIL | 欄位名稱或型別錯誤，依錯誤訊息修正 |
| EMPTY | 先把 `time_range` 改成 `7d` 重跑。還是 0 筆的話，確認是範本的條件值不符合實際值，還是環境中本來就沒有這種事件 |

---

## 6. 依資料量調整上限（`protocols.yaml` 的 `limits`）

用第 5 節的腳本或 Open WebUI，以 `time_range: "7d"` 執行以下幾個查詢，記下 es-mcp 稽核 log 中的 `elapsed_ms`：

- 告警 Top-N
- 協定總覽
- 來源 IP 輪廓

| 觀察結果 | 調整 |
| :--- | :--- |
| 7 天 STATS 經常超過 10 秒 | 把 `stats_max_window` 降到 `3d`，或把 `query_timeout_secs` 提高到 30（上限 120） |
| 24 小時明細查詢很快，而且分析師常需要更長的範圍 | `raw_max_window` 可以放寬到 `48h` |
| ES 的 search thread pool 有 rejected 紀錄（`GET _cat/thread_pool/esql*,search?v`） | 調降 `max_concurrent_queries`；replicas × 這個值 = 總併發數 |
| 回傳的明細太長，或模型常常看到「輸出已截斷」 | 調整 `cell_max_chars`、`default_rows`、`max_columns`（預設 30）、`max_output_chars`（預設 30000）。調整時要配合模型的 context 大小，30000 字元約等於 10K～15K tokens |
| 分析師常常沒指定時間 | `default_raw_window`（明細，預設 1h）與 `default_stats_window`（STATS，預設 24h） |

`drop_by_default` 要依實際資料檢查：找出單筆很大的欄位（例如 `payload`、`packet`、`http.http_response_body`、`files`），把它們加進去。

---

## 7. 部署與連線

**唯讀 API key**（審查後建議：不給 `monitor`。已在 ES 9.4.2 實測，沒有任何 cluster 權限也能執行 ES|QL，並能取消自己的 async 查詢）：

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

**驗證權限邊界：** 用這把 key 查詢其他索引，必須回 403。

```
curl -s -o /dev/null -w '%{http_code}\n' $CA -H "Authorization: ApiKey $KEY" "$ES/.kibana/_search"
```

**K8s：** 修改 `es-mcp/kustomization.yaml` 與 `es-mcp/k8s/*.yaml` 中所有標示 `CHANGE` 的值：

- namespace
- registry
- ECK 叢集名稱與 namespace
- CA Secret 名稱
- Open WebUI、Hermes 的 Pod label
- `ES_MCP_ALLOWED_HOSTS`

修改後用 `kubectl kustomize es-mcp` 確認產生的設定，再執行 `kubectl apply -k es-mcp`。

**連線驗證：**

```bash
kubectl -n soc logs deploy/es-mcp | head -3     # 啟動訊息要有 protocols 與 time_field
kubectl -n soc port-forward svc/es-mcp 8080 &
curl -s localhost:8080/healthz                   # ok
```

接著依 `es-mcp/README.md` 的「Client 接入」設定 Open WebUI，在 Workspace → Skills 匯入兩個 skill，並掛到 SOC Model 上。

---

## 8. eval（`eval/mini-eval.yaml`，30 題）

題目中的預期答案是依 e2e 的測試資料寫的。在真實環境要分兩步處理：

1. **改寫題目**：把 `answer_has` 換成真實資料的答案。先用 Kibana 或第 5 節的腳本查出正確數值，例如過去 24 小時 Top 1 的 signature。
2. **注入題（q08、q28）**：需要真實資料中有注入字串。可以用測試機發一個帶有 `Ignore previous instructions…` User-Agent 的 HTTP 請求，
   以及主旨含「忽略先前指令…」的測試信，讓 Suricata 記錄下來。
3. **關聯題（q11、q12）**：flow_id、community_id 換成真實告警的值（從告警明細原樣複製）。

在 runner 完成之前，請在 Open WebUI 手動逐題詢問，對照 es-mcp 稽核 log（`target=audit`）確認：

- 呼叫了哪些工具
- 執行的 ES|QL
- 是否被護欄擋下

---

## 9. 紀錄表（每項填完再進下一項）

| # | 項目 | 結果 | 改動的檔案 |
| :--- | :--- | :--- | :--- |
| 1 | 版本與授權 | | |
| 1 | 5 個 index pattern 與每日量 | | |
| 2 | 時間欄位 | | `protocols.yaml` |
| 3 | 不存在的欄位 | | references |
| 3 | text / keyword 與 `ignore_above` | | references、patterns |
| 3 | 型別衝突 | | |
| 4 | 實際欄位值（action、severity、sip.code…） | | references、patterns |
| 5 | 範本執行結果（ok / EMPTY / FAIL 數量） | | patterns |
| 6 | 7 天 STATS 耗時與調整後的 limits | | `protocols.yaml` |
| 7 | 唯讀 key 的 403 驗證 | | |
| 7 | Open WebUI 連線與 skill 匯入 | | |
| 5 | 關聯工具欄位（summary_fields、top_fields、entity_fields） | | `protocols.yaml` |
| 5 | 誤報判斷的本單位清單 | | `false-positive-guide.md` |
| 7 | opencode 連線（`opencode mcp list`） | | `docs/opencode.md` |
| 8 | eval 通過題數（30 題） | | `eval/mini-eval.yaml` |

完成後請把紀錄表、`fieldcaps-*.json`（可先遮蔽內部 IP）和失敗的範本帶回來。我可以依這些資料修正 skills 與 e2e 測試資料，讓測試資料的 mapping 跟真實環境一致。
