# airgap 下載與離線驗證

聯網端：Debian 13 amd64，需要 Docker、git、python3、curl。離線端：Debian 13 amd64、Docker 29、Compose v5。

## 聯網端

版本只定義在 `scripts/download.sh` 開頭；改版本時同步本表，`es-mcp/scripts/dev.sh test` 會檢查。

| 元件 | 版本／映像 | 來源 | 群組 | 估計大小 |
| :--- | :--- | :--- | :--- | :--- |
| es-mcp | `es-mcp:dev`、`es-mcp:deps`（本機建置，Rust 1.100） | 本 repo | project | 約 0.9 GB（`deps` 含工具鏈與已編譯相依） |
| distroless 基底 | `gcr.io/distroless/cc-debian13:nonroot` | gcr.io | project | 併入上列 |
| git bundle、skills zip、`verify-offline.sh` | — | 本 repo | project | < 10 MB |
| Elasticsearch | `docker.elastic.co/elasticsearch/elasticsearch:9.4.2` | docker.elastic.co | elastic | 約 0.9 GB（只給 e2e） |
| Open WebUI | `ghcr.io/open-webui/open-webui:v0.14.0` | ghcr.io | clients | 約 1.5 GB |
| Hermes Agent | `nousresearch/hermes-agent:v1.0.1` | Docker Hub | clients | 約 1 GB |
| opencode | `ghcr.io/anomalyco/opencode:1.19.6` | ghcr.io | clients | 約 0.15 GB |
| vLLM | `vllm/vllm-openai:v0.35.0` | Docker Hub | vllm（需指定） | 約 10 GB |
| kubectl | `v1.37.4`（官方 sha256 驗證） | dl.k8s.io | bin | 約 60 MB |
| opencode 執行檔 | `v1.19.6`（GitHub release digest 驗證） | github.com | bin | 約 50 MB |
| Debian 套件 | docker-ce、docker-ce-cli、containerd.io、docker-buildx-plugin、docker-compose-plugin、git、python3、curl、ca-certificates 與相依 | download.docker.com、deb.debian.org | debs | 約 150 MB |

大小為 gzip 後的估計值，實際以 `MANIFEST` 為準。模型權重不在清單內。

```bash
git commit -am "…"                  # git bundle 只含已 commit 的內容
scripts/download.sh                 # 預設：project elastic clients debs bin
scripts/download.sh vllm            # 另外下載 vLLM
scripts/download.sh clients bin     # 只更新指定群組，SHA256SUMS、MANIFEST 與 tar 會重新產生
```

產出：

| 路徑 | 內容 |
| :--- | :--- |
| `packages/images/*.tar.gz` | `docker save` 的映像 |
| `packages/debs/`、`packages/bin/` | Debian 套件與 Docker 金鑰；kubectl、opencode 執行檔 |
| `packages/repo/elastic-stack-mcp.bundle` | git repo（含歷史） |
| `packages/skills/*.zip` | 每個 skill 一個 zip，可匯入 Open WebUI |
| `packages/verify-offline.sh` | 離線驗證腳本 |
| `packages/MANIFEST` | 每個檔案的大小（bytes）；每個映像的 tag、image id、repo digest（本機建置的 `es-mcp:*` 沒有 repo digest，記為 `-`） |
| `packages/SHA256SUMS` | 所有檔案（含 MANIFEST）的 sha256 |
| `elastic-stack-mcp-airgap-<日期>.tar` 與 `.sha256` | 整個 `packages/` 打包成單一檔案，搬運用 |

## 離線端

### 1. 匯入

```bash
sha256sum -c elastic-stack-mcp-airgap-<日期>.tar.sha256
tar -xf elastic-stack-mcp-airgap-<日期>.tar && cd packages

sudo apt-get install -y ./debs/*.deb            # 乾淨的 Debian 13 才需要
sudo usermod -aG docker "$USER"                 # 重新登入後生效
sudo install -m 0755 bin/kubectl /usr/local/bin/kubectl
tar -xzf bin/opencode-linux-x64.tar.gz && sudo install -m 0755 opencode /usr/local/bin/opencode

for f in images/*.tar.gz; do docker load < "$f"; done
git clone repo/elastic-stack-mcp.bundle ../elastic-stack-mcp
```

有內部 registry 時重新 tag 後推上去：

```bash
docker tag es-mcp:dev registry.internal/soc/es-mcp:0.1.0 && docker push registry.internal/soc/es-mcp:0.1.0
```

### 2. 設定

1. 依 [docs/real-env-adaptation.md](docs/real-env-adaptation.md) 建立唯讀 API key，取得 ECK 的 CA（`ca.crt`）。
2. 存放 secrets（容器以 uid 65532 讀取，靠目錄權限保護）：

   ```bash
   install -d -m 0700 ~/.config/es-mcp
   install -m 0644 es-api-key ca.crt ~/.config/es-mcp/
   ```

3. 部署 HTTP 服務（K8s）見 [es-mcp/README.md](es-mcp/README.md)；client 設定見 [clients/](clients/)。

### 3. 驗證

```bash
./verify-offline.sh --packages . \
  --es-url https://<es-host>:9200 --ca ~/.config/es-mcp/ca.crt --api-key-file ~/.config/es-mcp/es-api-key \
  [--mcp-url https://<es-mcp-host> --mcp-token-file <token 檔> --mcp-ca <CA>]
```

| 項目 | 通過條件 |
| :--- | :--- |
| 1 校驗碼 | `sha256sum -c SHA256SUMS` 全部通過 |
| 2 映像 | MANIFEST 中每個 tag 都已載入，image id 相同 |
| 3 ES 認證 | 帶 `--cacert` 與 API key 呼叫 `/_security/_authenticate` 成功；不帶 CA 時 TLS 驗證失敗 |
| 4 權限 | `_has_privileges`：5 個 rollover pattern 只有 `read`、`view_index_metadata`；`.kibana*`、`.security*`、`logs-*`、`*` 等沒有 `read`；沒有 cluster 權限。不寫入任何資料 |
| 5 stdio | `docker run -i --rm es-mcp:dev`：initialize、tools/list（5 個工具）、`get_field_catalog` 有欄位，stdout 只有 JSON-RPC |
| 6 HTTP | 有 `--mcp-url` 時：`/healthz` 回 `ok`，帶 Bearer 的 tools/list 成功 |

### 4. 離線重新建置與測試

```bash
cd elastic-stack-mcp/es-mcp
export ES_MCP_OFFLINE=1          # 使用已載入的 es-mcp:deps，建置時停用網路
scripts/dev.sh test
scripts/dev.sh image
scripts/dev.sh e2e               # 只用它自己啟動的測試 ES，不要指向正式叢集
```

distroless 在內部 registry 名稱不同時加 `ES_MCP_RUNTIME_IMAGE=registry.internal/distroless/cc-debian13:nonroot`。
修改 `Cargo.toml` 或 `Cargo.lock` 後離線建置會失敗，要回聯網端重新下載。

## 啟動 client（單機）

```bash
docker run -d --name open-webui -p 3000:8080 -v open-webui:/app/backend/data \
  -e OFFLINE_MODE=true ghcr.io/open-webui/open-webui:v0.14.0

docker run -d --name hermes --network host -v ~/.hermes:/opt/data \
  nousresearch/hermes-agent:v1.0.1 gateway run
```
