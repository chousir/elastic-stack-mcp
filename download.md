# 下載本案所需套件（airgap 用）

在**可連網**的 Debian 13（amd64）機器執行 `scripts/download.sh`，所有檔案會下載到 `packages/`，整個資料夾再搬進 airgap 環境。
`packages/` 已列入 `.gitignore`，不會進 git。

前提：可連網的機器上要有 Docker、git、python3、curl。

## 版本（2026-12-11 查詢官方 registry／release 確認為最新）

| 元件 | 版本／映像 | 群組 | 用途 |
| :--- | :--- | :--- | :--- |
| es-mcp | `es-mcp:dev`、`es-mcp:deps`（本機建置，Rust 1.100） | project | MCP Server；`deps` 供 airgap 內離線重新建置 |
| distroless 基底 | `gcr.io/distroless/cc-debian13:nonroot` | project | es-mcp 執行映像的基底 |
| Elasticsearch | `docker.elastic.co/elasticsearch/elasticsearch:9.4.2` | elastic | 只給 e2e 測試用，版本對齊正式叢集 9.4.2 |
| Open WebUI | `ghcr.io/open-webui/open-webui:v0.14.0` | clients | 分析師介面 |
| Hermes Agent | `nousresearch/hermes-agent:v1.0.1` | clients | 排程分析 |
| opencode | `ghcr.io/anomalyco/opencode:1.19.6`，另含單一執行檔 `v1.19.6` | clients、bin | 工程師 client（見 `docs/opencode.md`） |
| vLLM | `vllm/vllm-openai:v0.35.0` | vllm | 推論服務（約 20 GB，只在指定 `vllm` 時下載） |
| kubectl | `v1.37.4` | bin | K8s 部署（下載時用官方 sha256 驗證） |
| Debian 套件 | docker-ce、docker-ce-cli、containerd.io、docker-buildx-plugin、docker-compose-plugin、git、python3、curl、ca-certificates，含所有相依 | debs | 在乾淨的 Debian 13 上離線安裝 |

註：
- 正式叢集是 Elasticsearch 9.4.2；9.4 系列目前最新的修補版是 9.4.10。
- opencode 最新的是 2.x，但本案設定只在 1.19.6 驗證過（見 `docs/opencode.md`）。
- 模型權重不在這份清單裡，依選用的模型另外下載。

版本寫在 `scripts/download.sh` 開頭；修改時要同步本表，`scripts/check.py` 會檢查兩邊是否一致。

## 下載

```bash
scripts/download.sh                 # 預設：project elastic clients debs bin
scripts/download.sh vllm            # 另外下載 vLLM
scripts/download.sh clients bin     # 只下載指定群組
```

`project` 會打包 git repo，**未 commit 的修改不會包進去**，請先 commit。

## packages/ 內容

| 路徑 | 內容 |
| :--- | :--- |
| `images/es-mcp.tar.gz` | `es-mcp:dev`、`es-mcp:deps`、distroless 基底 |
| `images/elasticsearch.tar.gz` | ES 9.4.2（e2e 用） |
| `images/open-webui.tar.gz`、`hermes-agent.tar.gz`、`opencode.tar.gz` | 三個 client |
| `images/vllm-openai.tar.gz` | vLLM（有指定時才有） |
| `debs/*.deb`、`debs/docker.asc` | Debian 13 套件與 Docker 套件庫金鑰 |
| `bin/kubectl`、`bin/opencode-linux-x64.tar.gz` | 單一執行檔 |
| `repo/elastic-stack-mcp.bundle` | 整個 git repo（含歷史） |
| `skills/soc-*.zip` | 每個 skill 一個 zip，可直接匯入 Open WebUI |
| `SHA256SUMS` | 所有檔案的校驗碼 |

## 在 airgap 環境安裝

```bash
cd packages && sha256sum -c --quiet SHA256SUMS

# 1. Debian 套件（Docker、git、python3）
sudo apt-get install -y ./debs/*.deb
sudo usermod -aG docker "$USER"            # 重新登入後生效

# 2. 執行檔
sudo install -m 0755 bin/kubectl /usr/local/bin/kubectl
tar -xzf bin/opencode-linux-x64.tar.gz && sudo install -m 0755 opencode /usr/local/bin/opencode

# 3. 映像
for f in images/*.tar.gz; do docker load < "$f"; done

# 4. 原始碼
git clone repo/elastic-stack-mcp.bundle elastic-stack-mcp
```

已實測：在斷網的 Debian 13 容器中安裝 `debs/` 成功（Docker 29.10.2、Compose v5.8.1），`bin/` 的校驗碼驗證通過；表中的映像 tag 都已向 registry 確認存在。

如果有內部 registry，把映像重新 tag 後推上去，例如：

```bash
docker tag ghcr.io/open-webui/open-webui:v0.14.0 registry.internal/soc/open-webui:v0.14.0
docker push registry.internal/soc/open-webui:v0.14.0
```

之後的部署步驟見 `README.md` 的「airgap 安裝流程」。

## 啟動 client（單機範例）

```bash
# Open WebUI：介面在 http://<host>:3000；OFFLINE_MODE 會關閉對外下載
docker run -d --name open-webui -p 3000:8080 -v open-webui:/app/backend/data \
  -e OFFLINE_MODE=true ghcr.io/open-webui/open-webui:v0.14.0

# Hermes：設定與 skills 放在 ~/.hermes（容器內是 /opt/data）
docker run -d --name hermes --network host -v ~/.hermes:/opt/data \
  nousresearch/hermes-agent:v1.0.1 gateway run
```

各 client 連接 es-mcp 的方式：Open WebUI 見 v3 規劃書 §6.2，opencode 見 `docs/opencode.md`。

## 更新版本

1. 在可連網的機器修改 `scripts/download.sh` 開頭的版本，以及本文件的表格。
2. 執行 `es-mcp/scripts/dev.sh test`，它會檢查兩邊是否一致。
3. 重新下載，搬進 airgap。
