# elastic-stack-mcp

用 MCP 讓 LLM client 唯讀查詢 Elasticsearch 9.4.2（Basic 授權）中的 Suricata 8 EVE 資料。

| 路徑 | 內容 |
| :--- | :--- |
| `es-mcp/` | MCP Server（Rust），5 個唯讀工具與護欄，stdio 與 Streamable HTTP，見 [es-mcp/README.md](es-mcp/README.md) |
| `skills/elastic-query-basics/` | 通用 Skill：探索欄位、ES\|QL 寫法、時間範圍、輸出上限、錯誤重試 |
| `pipelines/` | 分析 workflow，規範見 [pipelines/README.md](pipelines/README.md) |
| `clients/` | opencode、Open WebUI、Hermes 設定範本 |
| `scripts/` | `download.sh`、`verify-offline.sh`（見 [download.md](download.md)）、`check.py`（倉庫規則） |
| `docs/real-env-adaptation.md` | 接上真實叢集的調整步驟 |

## 相依

### 建置與測試（全部在容器內）

| 相依 | 版本 | 用途 |
| :--- | :--- | :--- |
| Docker Engine（BuildKit）與 Compose | Docker 29、Compose v5 | 建置、測試、e2e |
| `rust:1.100-slim-trixie` | Rust 1.100 | 編譯環境，產生 `es-mcp:deps` |
| `gcr.io/distroless/cc-debian13:nonroot` | Debian 13 | 執行映像基底 |
| `docker.elastic.co/elasticsearch/elasticsearch:9.4.2` | 9.4.2 | e2e |
| bash、git、curl、python3（標準函式庫） | Debian 13 內附 | 腳本與 `scripts/check.py` |

Rust crates（鎖定在 `es-mcp/Cargo.lock`）：

| 用途 | crates |
| :--- | :--- |
| MCP 與 HTTP | rmcp 3（stdio、Streamable HTTP；關閉 chrono）、axum 0.8、tokio、tokio-util |
| 連 Elasticsearch | reqwest 0.13（rustls） |
| 設定與資料格式 | serde、serde_json、serde_yaml_ng |
| 時間 | jiff |
| log、錯誤、指標 | tracing、tracing-subscriber、anyhow、thiserror、metrics、metrics-exporter-prometheus |
| token 比對 | subtle |
| 測試 | wiremock |

### 部署與使用

| 相依 | 版本 | 用途 |
| :--- | :--- | :--- |
| Elasticsearch / Kibana | 9.4.2，Basic | 資料來源；es-mcp 只用唯讀 API key（`"cluster": []`） |
| ECK | 依現有環境 | CA：`<cluster>-es-http-certs-public` |
| Kubernetes、kubectl | 依現有環境 | 部署 HTTP 模式 |
| Open WebUI | v0.14.0 | 分析師介面（HTTP） |
| opencode | 1.19.6 | 工程師 client（stdio 或 HTTP） |
| Hermes Agent | v1.0.1 | 排程 client（HTTP 或 stdio） |
| vLLM | v0.35.0 | 推論（OpenAI 相容 API，需 function calling） |

不使用：Agent Builder、`elastic` CLI、官方 `docker.elastic.co/mcp/elasticsearch`、任何付費功能。

## 流程

1. 聯網端：`scripts/download.sh` 建置 `es-mcp:dev`（執行用）與 `es-mcp:deps`（離線重建用），連同其他映像產生 `packages/` 與 `elastic-stack-mcp-airgap-<日期>.tar`（[download.md](download.md)）。
2. 離線端：`docker load` 後直接使用 `es-mcp:dev`，不需建置；設定後以 `verify-offline.sh` 驗證（[download.md](download.md)）。改程式碼才需重建：`ES_MCP_OFFLINE=1 es-mcp/scripts/dev.sh image`。
3. 依 [docs/real-env-adaptation.md](docs/real-env-adaptation.md) 建立 API key、確認 mapping，部署 es-mcp（[es-mcp/README.md](es-mcp/README.md)）。
4. 設定 client：[clients/opencode](clients/opencode/README.md)、[clients/open-webui](clients/open-webui/README.md)、[clients/hermes](clients/hermes/README.md)。
