# elastic-stack-mcp

這個專案是 SOC AI 分析平台，用來分析存放在 Elasticsearch 9.4.2（Basic 授權）中的 Suricata 8 EVE 資料。

| 路徑 | 內容 |
| :--- | :--- |
| `es-mcp/` | MCP Server（Rust），提供唯讀查詢工具與護欄，見 [es-mcp/README.md](es-mcp/README.md) |
| `soc-skills/` | 分析知識與流程（Agent Skills），見 [soc-skills/README.md](soc-skills/README.md) |
| `eval/` | 評測題庫（30 題） |
| `clients/opencode/` | opencode 設定與唯讀分析 agent，見 [docs/opencode.md](docs/opencode.md) |
| `scripts/` | `download.sh`（下載 airgap 套件，見 [download.md](download.md)）、`check.py`（倉庫規則檢查） |
| `docs/real-env-adaptation.md` | 接上真實叢集與真實資料時的調整步驟 |

規劃書：`suricata_ai_agent_elasticsearch_9_4_2_v3.md`

## 相依

### 建置與測試（所有編譯與測試都在容器內進行）

| 相依 | 版本 | 用途 |
| :--- | :--- | :--- |
| Docker Engine（內建 BuildKit）與 Compose | Docker 29、Compose v5（Debian 13 套件見 `download.md`） | 建置、測試、e2e。使用預設的 `docker` builder |
| `rust:1.100-slim-trixie` | Rust 1.100 | 編譯環境（含 rustfmt、clippy），產生 `es-mcp:deps` |
| `gcr.io/distroless/cc-debian13:nonroot` | Debian 13 | 執行映像的基底 |
| `docker.elastic.co/elasticsearch/elasticsearch:9.4.2` | 9.4.2 | 只有 e2e 測試會用到 |
| bash、git、curl、python3（只用標準函式庫） | Debian 13 內附 | 腳本、打包、`scripts/check.py` |

Rust crates（版本鎖定在 `es-mcp/Cargo.lock`）：

| 用途 | crates |
| :--- | :--- |
| MCP 與 HTTP | rmcp 3（關閉 chrono）、axum 0.8、tokio、tokio-util |
| 連 Elasticsearch | reqwest 0.13（rustls） |
| 設定與資料格式 | serde、serde_json、serde_yaml_ng |
| 時間 | jiff |
| log、錯誤、指標 | tracing、tracing-subscriber、anyhow、thiserror、metrics、metrics-exporter-prometheus |
| token 比對 | subtle |
| 測試 | wiremock |

### 部署與使用

| 相依 | 版本 | 用途 |
| :--- | :--- | :--- |
| Elasticsearch | 9.4.2，Basic 授權 | 資料來源。es-mcp 只用一把唯讀 API key，不需要 cluster 權限 |
| Kubernetes 與 kubectl | kubectl v1.37.4（內建 kustomize） | 部署。也可以直接 `docker run` |
| ECK | 依現有環境 | 需要叢集 CA（`<cluster>-es-http-certs-public`） |
| Open WebUI | v0.14.0 | 分析師介面（MCP Streamable HTTP） |
| opencode | 1.19.6 | 工程師 client，見 [docs/opencode.md](docs/opencode.md) |
| Hermes Agent | v1.0.1 | 排程 client |
| vLLM | v0.35.0 | 推論服務（OpenAI 相容 API，需支援 function calling） |

各元件的映像與下載方式見 [download.md](download.md)。

### 不需要的東西

- **elastic CLI**：不使用。所有存取 ES 的動作都經過 es-mcp。
- **本機 Rust 工具鏈、Node.js**：不需要。編譯與測試都在容器內進行。
- **Kibana 寫入權限**：目前的工具都是唯讀。

## airgap 安裝流程

整個流程是：先在可以連網的機器打包，搬進 airgap 環境後載入、部署。之後要在 airgap 內修改程式並重新測試或建置也可以，**唯一的例外是新增或升級 Rust 相依**，那需要回到可連網的機器重新打包。

### 1. 在可連網的機器下載

```bash
git commit -am "…"          # git bundle 只包含已 commit 的內容
scripts/download.sh         # 產生 packages/，內容與選項見 download.md
```

### 2. 搬入 airgap 後安裝

依 `download.md` 的「在 airgap 環境安裝」：驗證校驗碼、安裝 Debian 套件與執行檔、`docker load` 映像、`git clone` bundle。
映像必須載入 Docker image store，離線建置時才找得到。

如果環境有內部 registry，把執行映像推上去：

```bash
docker tag es-mcp:dev registry.internal/soc/es-mcp:0.1.0 && docker push registry.internal/soc/es-mcp:0.1.0
```

### 3. 部署

1. 依 `docs/real-env-adaptation.md` 第 7 節建立唯讀 API key 與 K8s Secret。
2. 修改 `es-mcp/kustomization.yaml` 與 `es-mcp/k8s/` 中標示 `CHANGE` 的值，image 指向內部 registry。
3. 執行 `kubectl apply -k es-mcp`。

如果不用 K8s，可以直接執行容器：

```bash
docker run -d -p 8080:8080 \
  -v $PWD/tokens:/run/secrets/tokens:ro -e ES_MCP_CLIENT_TOKENS_FILE=/run/secrets/tokens \
  -v $PWD/es-api-key:/run/secrets/es-api-key:ro -e ES_API_KEY_FILE=/run/secrets/es-api-key \
  -v $PWD/ca.crt:/run/secrets/ca.crt:ro -e ES_CA_CERT=/run/secrets/ca.crt \
  -e ES_URL=https://<es-host>:9200 -e ES_MCP_ALLOWED_HOSTS=<對外的 host 名稱> \
  es-mcp:dev
```

4. Skills：在 Open WebUI 的 Workspace → Skills → Import 匯入 `packages/skills/*.zip`。opencode 與 Hermes 則把資料夾複製到各自的 skills 目錄（見 `soc-skills/README.md`）。
5. 依 `docs/real-env-adaptation.md` 確認時間欄位、mapping 與實際欄位值，再修改 skills。

### 4. 在 airgap 內測試與重新建置

```bash
cd elastic-stack-mcp/es-mcp
export ES_MCP_OFFLINE=1                  # 使用已載入的 es-mcp:deps，建置時停用網路
scripts/dev.sh test                      # 倉庫規則檢查、fmt、clippy、單元與整合測試
scripts/dev.sh image                     # 重新建置 es-mcp:dev
scripts/dev.sh e2e                       # 需要 ES 9.4.2 映像（download.sh 的 elastic 群組）
```

- 如果 distroless 基底在內部 registry 上的名稱不同，加上 `ES_MCP_RUNTIME_IMAGE=registry.internal/distroless/cc-debian13:nonroot`。
- **e2e 只能用它自己啟動的測試 ES。** 它會刪除並重建索引，絕對不要指向正式叢集。
- 修改 `Cargo.toml` 或 `Cargo.lock`（新增或升級相依）之後，離線建置會失敗，要在可連網的機器重新執行步驟 1。

### 5. 更新

在可連網的機器 `git pull` 後重新執行步驟 1，產生新的 bundle。搬入後依序執行：

1. `git pull` 新的 bundle
2. `docker load` 新的映像
3. 部署
