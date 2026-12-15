# es-mcp

查詢 Elasticsearch 9.4 中 Suricata 8 EVE 資料的 MCP Server（Rust），唯讀、附護欄。使用流程見 [../README.md](../README.md)。

## 相依

| 相依 | 版本 | 用途 |
| :--- | :--- | :--- |
| Docker Engine（BuildKit）與 Compose | Docker 29、Compose v5 | 建置、測試、e2e |
| `rust:1.100-slim-trixie` | Rust 1.100 | 編譯環境，產生 `es-mcp:deps` |
| `gcr.io/distroless/cc-debian13:nonroot` | Debian 13 | 執行映像基底 |
| `docker.elastic.co/elasticsearch/elasticsearch:9.4.2` | 9.4.2 | e2e |
| bash、git、curl、python3（標準函式庫） | Debian 13 內附 | 腳本與 `scripts/check.py` |

Rust crates（鎖定在 `Cargo.lock`）：

| 用途 | crates |
| :--- | :--- |
| MCP 與 HTTP | rmcp 3（stdio、Streamable HTTP；關閉 chrono）、axum 0.8、tokio、tokio-util |
| 連 Elasticsearch | reqwest 0.13（rustls） |
| 設定與資料格式 | serde、serde_json、serde_yaml_ng |
| 時間 | jiff |
| log、錯誤、指標 | tracing、tracing-subscriber、anyhow、thiserror、metrics、metrics-exporter-prometheus |
| token 比對 | subtle |
| 測試 | wiremock |

## 建置與測試（一律在 Docker 內）

```bash
scripts/dev.sh fmt     # rustfmt
scripts/dev.sh check   # 快速 clippy
scripts/dev.sh test    # scripts/check.py、fmt、clippy -D warnings、單元與 wiremock 測試（含 stdio）
scripts/dev.sh e2e     # ES 9.4.2 端對端測試，並執行 skills/ 與 pipelines/ 的所有 ES|QL 區塊
scripts/dev.sh image   # 執行映像 es-mcp:dev
```

airgap 內設 `ES_MCP_OFFLINE=1`：使用已載入的 `es-mcp:deps`，建置時停用網路。

## 傳輸模式

同一個映像，用 `ES_MCP_TRANSPORT` 切換。所有 log（含稽核 `target=audit`）都寫 stderr。

| 模式 | 用途 | client 身分 |
| :--- | :--- | :--- |
| `http`（預設） | K8s 共用服務：`POST /mcp`（Bearer）、`GET /healthz`、`GET /metrics` | token 檔中的名稱 |
| `stdio` | client 在本機執行 `docker run -i --rm`，stdout 只有 JSON-RPC | `ES_MCP_CLIENT_NAME` |

HTTP：

```bash
docker run --rm -p 8080:8080 \
  -v "$PWD/tokens:/run/secrets/tokens:ro" -e ES_MCP_CLIENT_TOKENS_FILE=/run/secrets/tokens \
  -v "$PWD/es-api-key:/run/secrets/es-api-key:ro" -e ES_API_KEY_FILE=/run/secrets/es-api-key \
  -v "$PWD/ca.crt:/run/secrets/ca.crt:ro" -e ES_CA_CERT=/run/secrets/ca.crt \
  -e ES_URL=https://es.example:9200 -e ES_MCP_ALLOWED_HOSTS=es-mcp.example \
  es-mcp:dev
```

stdio：

```bash
docker run -i --rm \
  -v "$PWD/es-api-key:/run/secrets/es-api-key:ro" -e ES_API_KEY_FILE=/run/secrets/es-api-key \
  -v "$PWD/ca.crt:/run/secrets/ca.crt:ro" -e ES_CA_CERT=/run/secrets/ca.crt \
  -e ES_URL=https://es.example:9200 -e ES_MCP_TRANSPORT=stdio -e ES_MCP_CLIENT_NAME=opencode-alice \
  es-mcp:dev
```

容器以 uid 65532 執行，掛載的 key 與 CA 檔要對它可讀。

## 環境變數

| 變數 | 模式 | 說明 |
| :--- | :--- | :--- |
| `ES_URL` | 兩者 | 必填，`https://`，URL 不可帶帳密 |
| `ES_API_KEY_FILE` / `ES_API_KEY` | 兩者 | 唯讀 API key，必填其一；正式環境用 `_FILE` |
| `ES_CA_CERT` | 兩者 | ES 的 CA（ECK `<cluster>-es-http-certs-public`） |
| `ES_MCP_CONFIG_DIR` | 兩者 | `protocols.yaml` 所在目錄，預設 `/etc/es-mcp` |
| `ES_REQUEST_TIMEOUT_SECS` | 兩者 | 單次 ES 請求逾時，預設 30 |
| `ES_MCP_TRANSPORT` | 兩者 | `http`（預設）或 `stdio` |
| `ES_MCP_CLIENT_TOKENS_FILE` | http | 必填，每行 `名稱:token`，token 至少 32 字元 |
| `ES_MCP_ALLOWED_HOSTS` | http | 允許的 `Host`，預設 `localhost,127.0.0.1,::1` |
| `ES_MCP_LISTEN` | http | 預設 `0.0.0.0:8080` |
| `ES_MCP_CLIENT_NAME` | stdio | 稽核 log 的 client 名稱，預設 `stdio` |
| `ES_MCP_ALLOW_INSECURE_HTTP` | 兩者 | 只限 e2e 與測試：允許 `http://` 的 `ES_URL` |

協定、索引、上限（`limits`）、ECS 對照（`ecs_aliases`）與關聯欄位（`summary_fields`、`top_fields`、`entity_fields`）在 `config/protocols.yaml`。

## 工具

| 工具 | 說明 |
| :--- | :--- |
| `get_field_catalog` | 某協定索引的實際欄位與型別，標示索引間型別不一致的欄位 |
| `inspect_field_values` | 某欄位的 Top-N 值、占比、不同值數與資料時間範圍 |
| `run_guarded_esql` | 經護欄檢查的 ES\|QL |
| `correlate_by_flow` | 依 `flow_id` 或 `community_id`（1～50 個）合併 5 個協定的時間軸 |
| `pivot_entity_summary` | 單一 ip（可 CIDR）、domain、email、sid 在 5 個協定的事件數、首末次時間與 Top 值 |

關聯工具的查詢由程式產生：欄位先經 `_field_caps` 確認，使用者的值以 ES|QL 參數傳送。時間預設 24 小時、上限 7 天。

`run_guarded_esql` 護欄：

- 索引白名單；`FROM` 之後的指令限白名單（擋 FORK、ENRICH、LOOKUP、COMPLETION 等）。
- 擋 ECS 欄位並提示對應的 EVE 欄位。
- 明細查詢必須 KEEP；大欄位與 `_source` 只能用在 WHERE。
- 拒絕常見錯誤並說明改法：單引號、WHERE 用 `=`、`CASE WHEN`、LIKE 用 `%`、`flow_id` 加引號、在 WHERE 比較時間欄位。
- 時間窗：明細預設 1 小時、上限 24 小時；STATS 預設 24 小時、上限 7 天。
- 輸出：預設 100 列（最多 500）、30 欄、約 30,000 字元，超過截斷並註明。
- 逾時自動取消；ES 錯誤與警告附修正提示；log 內容跳脫後包在 `UNTRUSTED_LOG_DATA`。

指標：`es_mcp_tool_calls_total`、`es_mcp_guardrail_rejections_total`、`es_mcp_tool_duration_seconds`、`es_mcp_esql_cancelled_total`（只在 http 模式提供 `/metrics`）。

## K8s

```bash
kubectl -n soc create secret generic es-mcp-es-key --from-file=api-key=./es-api-key
kubectl -n soc create secret generic es-mcp-client-tokens --from-file=tokens=./tokens
# ECK 的 <cluster>-es-http-certs-public 複製到同一 namespace
kubectl apply -k .     # 先修改 kustomization.yaml 與 k8s/ 中標示 CHANGE 的值
```

API key 與 role 見 [../docs/real-env-adaptation.md](../docs/real-env-adaptation.md)，client 設定見 [../clients/](../clients/)。
