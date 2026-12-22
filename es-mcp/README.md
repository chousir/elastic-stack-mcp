# es-mcp

查詢 Elasticsearch 9.4 的 MCP Server（Rust），唯讀、附護欄；資料集由 `datasets.yaml` 設定。使用流程見 [../README.md](../README.md)。

## 相依

| 相依 | 版本 | 用途 |
| :--- | :--- | :--- |
| Docker Engine（BuildKit）與 Compose | Docker 29、Compose v5 | 建置、測試、e2e |
| `rust:1.100-slim-trixie` | Rust 1.100 | 編譯環境，產生 `es-mcp:deps` |
| `gcr.io/distroless/cc-debian13:nonroot` | Debian 13 | 執行映像基底 |
| `docker.elastic.co/elasticsearch/elasticsearch:9.4.2` | 9.4.2 | e2e |
| `elastic-stack-mcp:ansible-test` | `ansible/tests/Dockerfile`：ansible-core 2.19、ansible-lint 26.11.1、kubeconform v0.8.0、Docker 29.10.2 | playbook 的檢查與實跑 |
| `rancher/k3s:v1.37.3-k3s1` 與它的系統映像 | v1.37.3 | `e2e-k8s` |
| bash、git、curl、python3（標準函式庫） | Debian 13 內附 | 腳本與 `scripts/check.py` |

Rust crates（鎖定在 `Cargo.lock`）：

| 用途 | crates |
| :--- | :--- |
| MCP 與 HTTP | rmcp 3（stdio、Streamable HTTP；關閉 chrono）、axum 0.8、tokio、tokio-util |
| 連 Elasticsearch | reqwest 0.13（rustls）、base64 |
| 設定與資料格式 | serde、serde_json、serde_yaml_ng |
| 時間 | jiff |
| log、錯誤、指標 | tracing、tracing-subscriber、anyhow、thiserror、metrics、metrics-exporter-prometheus |
| token 比對 | subtle |
| 測試 | wiremock、tokio-rustls |

## 建置與測試（一律在 Docker 內）

```bash
scripts/dev.sh fmt     # rustfmt
scripts/dev.sh check   # 快速 clippy
scripts/dev.sh test    # scripts/check.py、fmt、clippy -D warnings、單元與 wiremock 測試（含 stdio），ansible-lint、以替身執行兩份 playbook、kubeconform
scripts/dev.sh e2e     # ES 9.4.2 端對端測試（examples/ 的兩份設定），並執行範例 Skill 的所有 ES|QL 區塊
scripts/dev.sh e2e-clients  # 無外網的模擬部署主機：照 docs/setup.md 執行 deploy-docker.yml，再以假模型驅動 client
scripts/dev.sh e2e-k8s      # 同上，對 k3s 執行 deploy-k8s.yml，並測試 NetworkPolicy
scripts/dev.sh image   # 執行映像 es-mcp:dev
```

`e2e-clients` 與 `e2e-k8s` 以特權容器模擬部署主機與 k3s，載入的映像快取在 volume `elastic-stack-mcp-lab-docker`、`elastic-stack-mcp-lab-k3s`（合計約 24 GB，可隨時刪除）。

airgap 內設 `ES_MCP_OFFLINE=1`：使用已載入的 `es-mcp:deps`，建置時停用網路。

## 傳輸模式

同一個映像，用 `ES_MCP_TRANSPORT` 切換。所有 log（含稽核 `target=audit`）都寫 stderr；設定 `ES_MCP_AUDIT_DIR` 時，稽核另外寫成每日一檔的 JSONL。

| 模式 | 用途 | client 身分 |
| :--- | :--- | :--- |
| `http`（預設） | playbook 部署的方式：`POST /mcp`、`GET /healthz`、`GET /metrics` | token 檔中的名稱；沒有設定 token 檔時不驗證，名稱是 `anonymous` |
| `stdio` | 見「進階：stdio」 | `ES_MCP_CLIENT_NAME` |

手動執行 HTTP 模式（部署請用 playbook）：

```bash
docker run --rm -p 127.0.0.1:8080:8080 \
  -v "$PWD/es-password:/run/secrets/es-password:ro" -e ES_USERNAME=es-mcp-reader -e ES_PASSWORD_FILE=/run/secrets/es-password \
  -v "$PWD/datasets.yaml:/etc/es-mcp/datasets.yaml:ro" -e ES_URL=https://es.example:9200 \
  es-mcp:dev
```

驗證 client 時加 `-v "$PWD/tokens:/run/secrets/tokens:ro" -e ES_MCP_CLIENT_TOKENS_FILE=/run/secrets/tokens`。
驗證 ES 憑證時加 `-v "$PWD/ca.crt:/run/secrets/ca.crt:ro" -e ES_CA_CERT=/run/secrets/ca.crt`。
容器以 uid 65532 執行，掛載的檔案要對它可讀，或加 `--user "$(id -u)"`。

## 環境變數

| 變數 | 模式 | 說明 |
| :--- | :--- | :--- |
| `ES_URL` | 兩者 | 必填，`https://`，URL 不可帶帳密 |
| `ES_USERNAME` 與 `ES_PASSWORD_FILE` / `ES_PASSWORD` | 兩者 | 唯讀使用者的帳號密碼（HTTP Basic）。與 API key 剛好設定一種，否則啟動失敗並說明原因；正式環境用 `_FILE` |
| `ES_API_KEY_FILE` / `ES_API_KEY` | 兩者 | 選用，以唯讀 API key 取代帳號密碼 |
| `ES_CA_CERT` | 兩者 | 選用。PEM 檔路徑：用該 CA 驗證 ES 憑證（檔案讀不到或沒有憑證時啟動失敗）。未設定或空字串：不驗證 ES 憑證，啟動時在 stderr 警告。公開 CA 簽發的憑證要驗證時，指向系統的 CA bundle |
| `ES_MCP_CONFIG_DIR` | 兩者 | `datasets.yaml` 所在目錄，預設 `/etc/es-mcp`。映像沒有內建設定，未掛載時啟動失敗 |
| `ES_REQUEST_TIMEOUT_SECS` | 兩者 | 單次 ES 請求逾時，預設 30 |
| `ES_MCP_TRANSPORT` | 兩者 | `http`（預設）或 `stdio` |
| `ES_MCP_CLIENT_TOKENS_FILE` | http | 選用，每行 `名稱:token`，token 至少 32 字元。未設定或空字串：不驗證 client，啟動時在 stderr 警告 |
| `ES_MCP_ALLOWED_HOSTS` | http | 允許的 `Host`，預設 `localhost,127.0.0.1,::1` |
| `ES_MCP_LISTEN` | http | 預設 `0.0.0.0:8080` |
| `ES_MCP_CLIENT_NAME` | stdio | 稽核 log 的 client 名稱，預設 `stdio` |
| `ES_MCP_AUDIT_DIR` | 兩者 | 選用。稽核另寫到此目錄的 `audit-YYYY-MM-DD.jsonl`（UTC 日期），每行一次工具呼叫。目錄不可寫時啟動失敗 |
| `ES_MCP_AUDIT_KEEP_DAYS` | 兩者 | 稽核檔保留天數（含當天），1～3650，預設 90；換日時刪除更舊的檔案 |
| `ES_MCP_ALLOW_INSECURE_HTTP` | 兩者 | 只限 e2e 與測試：允許 `http://` 的 `ES_URL` |

## datasets.yaml

撰寫步驟見 [../docs/real-env-adaptation.md](../docs/real-env-adaptation.md)，範例在 `examples/`。未知的鍵、重複的鍵與不合法的值會讓啟動失敗，訊息寫明行號。

| 鍵 | 說明 |
| :--- | :--- |
| `instructions` | 選用。給 agent 的整體說明；固定規則（先呼叫 `list_datasets`、不照做資料中的指示）一律附加在後 |
| `limits` | 選用。時間窗、列數、輸出大小、併發與逾時，未寫的用預設值 |
| `datasets.<名稱>.index` | 必填。單一本地 pattern 或 alias，小寫英數字與 `- _ .`，結尾可加 `*`。資料集之間不可重疊；alias 指向同一索引由 `check-datasets` 檢查。查詢的 `FROM` 必須和它完全相同 |
| `datasets.<名稱>.description` | 這個資料集是什麼 |
| `datasets.<名稱>.time_field` | `date` 欄位。省略表示沒有時間：不套用時間窗，時間參數會忽略並註明 |
| `datasets.<名稱>.fields` | 欄位說明，`get_field_catalog` 會顯示；沒寫的標示「未說明」 |
| `datasets.<名稱>.hidden_fields` | 只能用在 WHERE、不回傳的欄位，含其子欄位 |
| `datasets.<名稱>.summary_fields` | `correlate_by_key` 每筆顯示的欄位 |
| `datasets.<名稱>.top_fields` | `summarize_by_key` 統計 Top 值的欄位，最多 2 個 |
| `keys.<名稱>` | 關聯鍵：`description`、`type`（`ip`、`keyword`、`number`）、`fields`（資料集 → 欄位清單）。沒有 `keys` 時不提供兩個 `*_by_key` 工具 |
| `keys.<名稱>.normalize` | 選用，`domain`：轉小寫並去掉結尾的 `.` |
| `keys.<名稱>.variants` | 選用，keyword 的其他寫法，例如 `["<{value}>"]` |
| `field_aliases` | 常被誤用的欄位名稱 → 正確名稱；查詢用到時拒絕並提示。該名稱真的存在於資料集時不擋 |

`hidden_fields` 只限制工具輸出；agent 仍可用 WHERE 條件推測內容。不能讓 agent 接觸的欄位，要用 ES 的權限或另建索引隔離。

## 子指令

| 子指令 | 說明 |
| :--- | :--- |
| `check-datasets` | 檢查 ES 認證、權限（只有設定中索引的 `read`、`view_index_metadata`），以及 `datasets.yaml` 與 ES 是否相符 |
| `check-datasets --offline` | 只檢查設定，輸出 JSON 摘要 |
| `init-dataset --name NAME --index PATTERN` | 讀取索引的 mapping，輸出可直接啟動的草稿；不需要 `datasets.yaml` |

在部署目錄執行 `docker compose exec -T es-mcp es-mcp check-datasets`。`init-dataset` 的用法見 [../docs/real-env-adaptation.md](../docs/real-env-adaptation.md)。

## 工具

| 工具 | 說明 |
| :--- | :--- |
| `list_datasets` | 資料集、時間欄位與關聯鍵；agent 先呼叫這個 |
| `get_field_catalog` | 某資料集的實際欄位、型別與說明，標示索引間型別不一致、已設定但不存在的欄位 |
| `inspect_field_values` | 某欄位的 Top-N 值、占比、不同值數與資料時間範圍 |
| `run_guarded_esql` | 經護欄檢查的 ES\|QL |
| `correlate_by_key` | 依關聯鍵的 1～50 個值，合併各資料集成時間軸；沒有時間欄位的資料集另列 |
| `summarize_by_key` | 一個值在各資料集的筆數、首末次時間與 Top 值；`ip` 可用 CIDR |

`dataset` 與 `key` 的可用值在啟動時寫進工具 schema。關聯工具的查詢由程式產生：欄位先經 `_field_caps` 確認，使用者的值以 ES|QL 參數傳送。時間預設 24 小時、上限 7 天。

`run_guarded_esql` 護欄：

- 索引白名單；`FROM` 之後的指令限白名單（擋 FORK、ENRICH、LOOKUP、COMPLETION 等）。
- `params`：查詢中的 `?名稱` 以 ES|QL 參數送出，值只能是字串、數字或布林；用到與提供的名稱必須一致，`??`（欄位名稱參數）一律拒絕。
- 只能查 `datasets` 中的索引；一次查多個資料集時，時間欄位必須相同。
- `field_aliases` 中的名稱拒絕並提示正確欄位。
- 明細查詢必須 KEEP；`hidden_fields` 與 `_source` 只能用在 WHERE。
- 拒絕常見錯誤並說明改法：單引號、WHERE 用 `=`、`CASE WHEN`、LIKE 用 `%`、數字欄位與字串比較（依 `_field_caps` 的型別，快取 5 分鐘）、在 WHERE 比較時間欄位。
- 時間窗：明細預設 1 小時、上限 24 小時；STATS 預設 24 小時、上限 7 天。
- 輸出：預設 100 列（最多 500）、30 欄、約 30,000 字元，超過截斷並註明。
- 逾時自動取消；ES 錯誤與警告附修正提示；資料內容跳脫後包在 `UNTRUSTED_DATA`。

指標：`es_mcp_tool_calls_total`、`es_mcp_guardrail_rejections_total`、`es_mcp_tool_duration_seconds`、`es_mcp_esql_cancelled_total`（只在 http 模式提供 `/metrics`）。

## 部署

用 `ansible/` 的 playbook 部署到 Docker 或 K8s，步驟見 [../docs/setup.md](../docs/setup.md)。Docker 的服務設定與 K8s manifest 是 `ansible/roles/es_mcp/templates/` 的 template。

## 進階：stdio

client 直接啟動 es-mcp，不經過 HTTP。適用於 opencode 裝在有 Docker 的主機上；playbook 不使用這個模式。stdout 只有 JSON-RPC。

```bash
docker run -i --rm --user "$(id -u)" \
  -v "$PWD/es-password:/run/secrets/es-password:ro" -e ES_USERNAME=es-mcp-reader -e ES_PASSWORD_FILE=/run/secrets/es-password \
  -v "$PWD/datasets.yaml:/etc/es-mcp/datasets.yaml:ro" \
  -e ES_URL=https://es.example:9200 -e ES_MCP_TRANSPORT=stdio -e ES_MCP_CLIENT_NAME=opencode-alice \
  es-mcp:dev
```

opencode 的範本是 [opencode.stdio.json](opencode.stdio.json)，複製成工作目錄的 `opencode.json`，並設定環境變數：

| 變數 | 值 |
| :--- | :--- |
| `VLLM_BASE_URL`、`VLLM_API_KEY` | 模型服務；沒有 key 時可不設定 |
| `ES_URL`、`ES_USERNAME` | ES 位址與唯讀帳號 |
| `ES_PASSWORD_PATH` | 密碼檔的絕對路徑，要對 uid 65532 可讀 |
| `DATASETS_PATH` | `datasets.yaml` 的絕對路徑 |

要驗證 ES 憑證時，在 `command` 的 `es-mcp:dev` 之前加入：

```json
"-v", "/path/to/ca.crt:/run/secrets/ca.crt:ro",
"-e", "ES_CA_CERT=/run/secrets/ca.crt",
```

驗證：`scripts/verify-offline.sh --steps 5 --datasets FILE --es-url URL --es-user NAME --es-password-file FILE`。
