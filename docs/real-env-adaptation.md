# 建立 datasets.yaml

把自己的索引接上 es-mcp：產生草稿 → 用本地 LLM 補說明 → 檢查欄位說明 → 定義關聯鍵 → 撰寫 pipeline Skill → 重跑 playbook。Kibana 的 role 要先包含這些索引，見 [setup.md](setup.md) 第 2 步。每個鍵的意義見 [es-mcp/README.md](../es-mcp/README.md) 的「datasets.yaml」。

> 不要把 `es-mcp/scripts/dev.sh e2e` 指向真實叢集：e2e 會刪除並重建索引與 index template。

## 1. 產生草稿

每個資料集執行一次，從索引的 mapping 產生。已經部署時，在部署目錄執行：

```bash
cd ~/elastic-mcp
docker compose exec -T es-mcp es-mcp init-dataset --name fw --index "fw-logs-*" > fw.yaml
```

K8s：

```bash
kubectl -n elastic-mcp exec deployment/es-mcp -- es-mcp init-dataset --name fw --index "fw-logs-*" > fw.yaml
```

還沒部署時，把唯讀使用者的密碼存成檔案後執行：

```bash
docker run --rm --network host --user "$(id -u)" -v "$PWD/es-password:/run/secrets/es-password:ro" \
  -e ES_URL=https://es.example:9200 -e ES_USERNAME=es-mcp-reader -e ES_PASSWORD_FILE=/run/secrets/es-password \
  es-mcp:dev init-dataset --name fw --index "fw-logs-*" > fw.yaml
```

草稿可以直接啟動 es-mcp。多個資料集時，把各檔 `datasets:` 底下的內容合併到 `datasets_file` 指定的那一份。

- 一個資料集是一組欄位相同的索引；欄位不同的索引分成不同資料集。
- 名稱不同的索引各設一個資料集。pipeline 要一起查時寫 `FROM fw-a-*, fw-b-*`（兩邊的 `time_field` 要相同），或在 ES 建 alias，把 alias 名稱當 `index`。
- 查詢的 `FROM` 必須和 `index` 完全相同：設成 `fw-*` 就不能 `FROM fw-a-*`。要分開查時拆成 `fw-a-*`、`fw-b-*` 兩個資料集。
- 資料集之間的索引不可重疊（例如 `fw-*` 與 `fw-a-*`），alias 指向同一個索引也算；`check-datasets` 會擋。
- 草稿有多個 `date` 欄位時，註解會列出候選；選事件發生的時間，不選寫入時間。
- 主檔類（商品、人員、資產）沒有事件時間，省略 `time_field`。

## 2. 用本地 LLM 補說明

讓 opencode 的 `data-analyst` 依實際的值補欄位說明，並找出關聯鍵的候選；資料只在本地模型與 ES 之間傳遞。Open WebUI 的「資料分析」模型也能用，欄位多時用 opencode 較穩定。

1. 把草稿放進 `datasets_file` 指定的 `datasets.yaml`，重跑 playbook。es-mcp 要先認得這個資料集，模型才查得到。
2. 執行 `docker compose run --rm opencode`，切到 `data-analyst`，貼上下面的 prompt，再附上草稿的 YAML。欄位很多時一次給一個資料集。
3. 檢查輸出，特別是標「（推測）」與「待確認」的欄位，用第 3 節的原則修正。
4. 貼回 `datasets.yaml`，重跑 playbook。

```text
這次是整理 es-mcp 的 datasets.yaml，不是分析工作，不要找或載入 pipeline Skill。
下面附上 init-dataset 產生的草稿，請依實際資料補上說明。

步驟：
1. 先呼叫 list_datasets，確認草稿中的資料集都在。
2. 每個資料集呼叫 get_field_catalog，找出說明空白的欄位。
3. 對這些欄位逐一呼叫 inspect_field_values（time_range: "7d"；沒有時間欄位的資料集不給時間參數）。
   數字欄位另用 run_guarded_esql 執行 STATS MIN/MAX 看範圍。
4. 每個欄位寫一句說明：意思、單位、代碼值各代表什麼、是否多值、編號在什麼範圍內唯一。
   - 從值推出來的加「（推測）」；看不出來寫「待確認」。
   - 不要把真實的帳號、email、IP、姓名等值寫進說明，只寫格式；列舉代碼可以列出。
5. 建議 hidden_fields（單筆很大的欄位）、summary_fields（一眼看懂一筆資料所需的欄位）、
   top_fields（最多 2 個，可聚合的 keyword、數字或 ip）。
6. 有兩個以上資料集時，找出格式相同、可能是同一個值的欄位，當作 keys 候選：
   從 A 取 3 個值，用 run_guarded_esql 在 B 查 `WHERE MV_CONTAINS(<欄位>, <值>) | STATS c = COUNT(*)`，
   回報命中數，並建議 type（ip、keyword、number）。

輸出：
- 完整的 YAML（datasets 與 keys），可以直接貼回 datasets.yaml，不要省略任何欄位。
- 一張表，列出標「（推測）」與「待確認」的欄位，以及判斷依據。
```

## 3. 檢查欄位說明

模型只靠說明判斷欄位意思。說明要寫到：

| 欄位 | 說明寫什麼 |
| :--- | :--- |
| 代碼、列舉值 | 每個值的意思，例如 `1 最嚴重` |
| 數字 | 單位，例如 `毫秒`、`新台幣` |
| 方向或角色會混淆的欄位 | 誰是發起端、何時相反 |
| 編號 | 在什麼範圍內唯一 |
| 多值欄位 | 標明多值 |

實際值用 `inspect_field_values` 確認。接著設定：

- `hidden_fields`：單筆很大或不應回傳的欄位。
- `summary_fields`：時間軸上一眼看懂一筆資料所需的欄位。
- `top_fields`：最能描述一組資料的 1～2 個欄位，型別要可聚合（keyword、數字、ip）。
- `field_aliases`：模型常寫錯的名稱，例如把 ECS 的 `source.ip` 對到 `src_ip`。稽核 log 中反覆出現的不存在欄位可以加進來。

## 4. 定義關聯鍵

同一個值出現在不同資料集、欄位名稱不同時，定義成一個 key：

```yaml
keys:
  sku:
    description: 商品編號
    type: keyword
    fields: { orders: [items.sku], shipments: [sku], products: [sku] }
```

| `type` | 適用 | 值的檢查 |
| :--- | :--- | :--- |
| `ip` | IP 位址 | 位址；`summarize_by_key` 可用 CIDR |
| `number` | 編號、數值 | 數字。欄位在某些索引是 keyword 也能比對 |
| `keyword` | 其他字串 | 完整比對，區分大小寫 |

欄位要有索引（`get_field_catalog` 的「可搜尋」為 ✓）。text 欄位改用 `.keyword` 子欄位。

## 5. 撰寫 pipeline Skill

固定的分析工作寫成 `pipeline-<名稱>/SKILL.md`，格式見 [skills/README.md](../skills/README.md)，範例見 [pipeline-ip-cross-protocol](../examples/suricata/skills/pipeline-ip-cross-protocol/SKILL.md)。領域知識與資料陷阱寫在這裡，不寫進通用 Skill。

## 6. 驗證

重跑 playbook：部署前先檢查 `datasets.yaml` 的格式，有變更時重新啟動 es-mcp，最後與 ES 比對。只想比對時，在部署目錄執行：

```bash
docker compose exec -T es-mcp es-mcp check-datasets
```

| 結果 | 處理 |
| :--- | :--- |
| `第 N 行，…` | 設定錯誤，依訊息修改該行 |
| 找不到符合的索引、沒有資料 | `index` 寫錯，或 role 沒有包含該 pattern |
| 缺少或多了權限 | 修改 Kibana 的 role（setup.md 第 2 步） |
| `time_field` 不存在或不是 date | 換成 date 欄位，或省略 |
| 警告：不存在的欄位 | 改名或刪除；工具會略過，但資訊會缺漏 |

接著執行 pipeline 中的所有 ES|QL，列出失敗與 0 筆的查詢（`es_mcp_auth_token: true` 時加上 `~/elastic-mcp/secrets/token-verify`）：

```python
# 用法：python3 -I run_esql_blocks.py http://127.0.0.1:8080/mcp <pipeline Skill 目錄> [token 檔]
import json, pathlib, sys, urllib.request
url, root = sys.argv[1:3]
headers = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream"}
if len(sys.argv) > 3:
    headers["Authorization"] = "Bearer " + pathlib.Path(sys.argv[3]).read_text().strip()
for md in sorted(pathlib.Path(root).glob("*/SKILL.md")):
    for block in md.read_text().split("```esql\n")[1:]:
        q, after = block.split("```", 1)
        q = "\n".join(l.strip() for l in q.splitlines()).strip()
        args = {"query": q, "time_range": "24h", "max_rows": 5}
        line = next((l.strip() for l in after.splitlines() if l.strip()), "")
        if line.startswith("參數：`"):
            args["params"] = json.loads(line.removeprefix("參數：`").removesuffix("`"))
        body = {"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": "run_guarded_esql", "arguments": args}}
        req = urllib.request.Request(url, json.dumps(body).encode(), headers)
        r = json.load(urllib.request.urlopen(req))["result"]
        text = r["content"][0]["text"]
        status = "FAIL" if r.get("isError") else ("EMPTY" if "回傳 0 列" in text else "ok")
        print(f"{status:5} {md.relative_to(root)}: {q.splitlines()[0][:60]}")
        if status == "FAIL":
            print("      ", text[:300])
```

FAIL：依錯誤訊息修正欄位或型別。EMPTY：改 `7d` 重跑；仍為 0 筆時，確認是條件值不符，還是本來就沒有這類資料。

## 7. 依資料量調整 `limits`

以 `time_range: "7d"` 執行 pipeline 的總覽查詢與 `summarize_by_key`，看稽核檔（`audit-YYYY-MM-DD.jsonl`）的 `elapsed_ms`：

| 觀察 | 調整 |
| :--- | :--- |
| 7 天 STATS 常超過 10 秒 | `stats_max_window` 降到 `3d`，或 `query_timeout_secs` 提高到 30（上限 120） |
| 明細很快且常需要更長範圍 | `raw_max_window` 放寬到 `48h` |
| ES thread pool 有 rejected（`_cat/thread_pool/esql*,search?v`） | 調降 `max_concurrent_queries`；replicas × 此值 = 總併發 |
| 常出現「輸出已截斷」 | 調整 `cell_max_chars`、`default_rows`、`max_columns`、`max_output_chars`（30000 字元約 10K～15K tokens） |
| 常未指定時間 | `default_raw_window`、`default_stats_window` |
| 結果標示「結果不完整」 | 有 shard 失敗；看 ES 健康狀態，或縮小時間範圍 |

client 等待工具的上限由 playbook 依 `query_timeout_secs` 加 30 秒產生，不用另外改。

### 大量資料範本

每天數億筆、保留數月時，從這組開始，再依上表調整：

```yaml
limits:
  raw_max_window: 1h
  stats_max_window: 24h
  default_raw_window: 15m
  default_stats_window: 1h
  default_rows: 30
  max_rows: 200
  cell_max_chars: 200
  max_columns: 15
  max_output_chars: 8000
  max_concurrent_queries: 4
  query_timeout_secs: 60
```

- WHERE 直接比對欄位，不要先 `TO_LOWER()` 或 `EVAL` 再比，否則用不到索引。
- 例行巡檢改成每小時跑、`time_range: "1h"`，不要一天跑一次 24 小時。
- 超過 24 小時的歷史與拓撲改查預先彙總的索引，見第 8 節。

### 本地模型的 token 預算

每個 session 的上下文約為：

固定前綴 + pipeline 步數 × 單次輸出 + 模型推理 ≤ vLLM `--max-model-len`

| 項目 | 估算 |
| :--- | :--- |
| 固定前綴 | 工具清單約 6000 字元，加上載入的 Skill（每份 5～7 KB），約 6K～8K tokens |
| 單次輸出 | `max_output_chars` ÷ 2.5，8000 字元約 3K～4K tokens |
| 模型推理與回答 | 預留 10K tokens |

以 5 步 pipeline、`max_output_chars: 8000` 計，約 35K～40K tokens，64K 上下文放得下。vLLM 的 KV cache 要容納「併發 session 數 × 這個數字」，不夠時調低 `max_output_chars` 或 `--max-num-seqs`。

## 8. 預先彙總：每日通聯

原始資料只適合查近期。歷史比對與拓撲改用 transform 每小時把原始事件彙總成每天每對 IP 一筆，資料量通常少幾個數量級。transform 在 Basic 授權可用。

建立（Kibana Dev Tools，用有 `transform_admin` 權限的帳號）：

```json
PUT _transform/edges-daily
{
  "source": { "index": ["alert-rollover-*", "http-rollover-*", "mail-rollover-*", "sip-rollover-*", "ike-rollover-*"] },
  "dest": { "index": "edges-daily" },
  "frequency": "1h",
  "sync": { "time": { "field": "@timestamp", "delay": "5m" } },
  "pivot": {
    "group_by": {
      "day": { "date_histogram": { "field": "@timestamp", "calendar_interval": "1d" } },
      "src_ip": { "terms": { "field": "src_ip" } },
      "dest_ip": { "terms": { "field": "dest_ip" } },
      "event_type": { "terms": { "field": "event_type" } }
    },
    "aggregations": {
      "events": { "value_count": { "field": "@timestamp" } },
      "first_seen": { "min": { "field": "@timestamp" } },
      "last_seen": { "max": { "field": "@timestamp" } }
    }
  }
}

POST _transform/edges-daily/_start
```

先用 `POST _transform/_preview`（同樣的內容，不含 `dest`）確認結果。

- 既有的歷史資料在第一次執行時補算，量大時要等一段時間。
- 一天結束後才會產生那天的彙總，所以最近 24 小時要查原始資料。
- 當天之後才寫入的舊資料不會補進彙總。

加入 `datasets.yaml`，並把 `edges` 加進 `keys.ip.fields`：

```yaml
  edges:
    index: edges-daily
    description: 每日 IP 通聯彙總（transform 產生），查超過 24 小時的歷史與拓撲
    time_field: day
    fields:
      day: 日期（UTC）
      src_ip: 來源 IP
      dest_ip: 目的 IP
      event_type: 事件類型
      events: 當天事件數
      first_seen: 當天第一次出現
      last_seen: 當天最後一次出現
```

`--tags es-role` 會依 `datasets.yaml` 重新產生角色，`edges-daily` 自動加入可讀索引。這個資料集每列已是彙總，查詢時加總 `events`，不要用 `COUNT(*)`。
