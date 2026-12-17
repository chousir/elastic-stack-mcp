# airgap 下載與離線驗證

聯網端：Debian 13 amd64，需要 Docker、git、python3、curl。離線端：Debian 13 amd64、Docker 29、Compose v5、ansible-core 2.19（Debian 套件）。

Docker、Ansible、kubectl、vLLM 與模型權重由環境自備，不在套件內。

## 聯網端

`project` 群組會在本機 `docker build` 出 `es-mcp:dev`（執行用）與 `es-mcp:deps`（離線重建用），離線端不需建置。

opencode 1.19.6 內建 `@ai-sdk/openai-compatible` 與模型清單，離線可直接使用，不需要額外的快取。

版本只定義在 `scripts/download.sh` 開頭；改版本時同步本表，`es-mcp/scripts/dev.sh test` 會檢查。

| 元件 | 版本／映像 | 來源 | 群組 | 估計大小 |
| :--- | :--- | :--- | :--- | :--- |
| es-mcp | `es-mcp:dev`、`es-mcp:deps`（本機建置，Rust 1.100） | 本 repo | project | 約 0.9 GB（`deps` 含工具鏈與已編譯相依） |
| distroless 基底 | `gcr.io/distroless/cc-debian13:nonroot` | gcr.io | project | 併入上列 |
| git bundle、skills zip、`verify-offline.sh` | — | 本 repo | project | < 10 MB |
| Elasticsearch | `docker.elastic.co/elasticsearch/elasticsearch:9.4.2` | docker.elastic.co | test | 約 0.9 GB（只給測試） |
| 測試主機 | `elastic-stack-mcp:ansible-test`（本機建置，含 ansible-lint、kubeconform） | 本 repo | test | 約 0.35 GB |
| k3s 與系統映像 | `rancher/k3s:v1.37.3-k3s1`、`rancher/mirrored-pause:3.10.2`、`rancher/mirrored-coredns-coredns:1.15.0`、`rancher/local-path-provisioner:v0.0.37`、`rancher/mirrored-library-busybox:1.38.0` | Docker Hub | test | 約 0.15 GB |
| Open WebUI | `ghcr.io/open-webui/open-webui:v0.14.0` | ghcr.io | clients | 約 1.5 GB |
| Hermes Agent | `nousresearch/hermes-agent:v1.0.1` | Docker Hub | clients | 約 1 GB |
| opencode | `ghcr.io/anomalyco/opencode:1.19.6` | ghcr.io | clients | 約 0.15 GB |
| opencode 執行檔 | `v1.19.6`（GitHub release digest 驗證） | github.com | bin | 約 50 MB（只給 stdio 進階用法） |

大小為 gzip 後的估計值，實際以 `MANIFEST` 為準。

```bash
git commit -am "…"                  # git bundle 只含已 commit 的內容
scripts/download.sh                 # 預設：project clients bin test；不在離線端跑測試時省略 test
scripts/download.sh clients bin     # 只更新指定群組，SHA256SUMS、MANIFEST 與 tar 會重新產生
```

產出：

| 路徑 | 內容 |
| :--- | :--- |
| `packages/images/*.tar.gz` | `docker save` 的映像 |
| `packages/bin/` | opencode 執行檔 |
| `packages/repo/elastic-stack-mcp.bundle` | git repo（含歷史） |
| `packages/skills/*.zip` | 每個 Skill（含 `examples/` 的 pipeline）一個 zip，可匯入 Open WebUI |
| `packages/verify-offline.sh` | 離線驗證腳本 |
| `packages/MANIFEST` | 每個檔案的大小（bytes）；每個映像的 tag、各層內容的雜湊、repo digest（本機建置的 `es-mcp:*` 沒有 repo digest，記為 `-`） |
| `packages/SHA256SUMS` | 所有檔案（含 MANIFEST）的 sha256 |
| `elastic-stack-mcp-airgap-<日期>.tar` 與 `.sha256` | 整個 `packages/` 打包成單一檔案，搬運用 |

## 離線端

部署步驟見 [docs/setup.md](docs/setup.md)。

### 驗證

playbook 結束前會自動執行 `scripts/verify-offline.sh`，參數取自 `main.yml`。單獨執行時自行帶參數，例如只檢查套件與 ES：

```bash
scripts/verify-offline.sh --packages ~/packages --datasets ~/elastic-mcp-config/datasets.yaml \
  --es-url https://es.example:9200 --es-user es-mcp-reader --es-password-file ~/elastic-mcp/es-mcp/secrets/es-password
```

省略 `--steps` 時執行參數足夠的步驟。所有參數見該檔開頭。

| 步驟 | 需要的參數 | 通過條件 |
| :--- | :--- | :--- |
| 1 校驗碼 | `--packages` | `sha256sum -c SHA256SUMS` 全部通過 |
| 2 映像 | `--packages` | MANIFEST 中每個 tag 都已載入，各層內容相同 |
| 3 ES 認證 | `--es-url` 與帳號密碼或 `--api-key-file` | `/_security/_authenticate` 成功。有 `--ca`：用該 CA 驗證憑證，且不帶 CA 時 TLS 驗證失敗。沒有 `--ca`：不驗證憑證，結果標示「未驗證 ES 憑證」 |
| 4 權限與資料集 | 同上，加 `--datasets` | `es-mcp check-datasets`：`datasets.yaml` 的索引只有 `read`、`view_index_metadata`；`.kibana*`、`.security*`、`logs-*`、`*` 等沒有 `read`；沒有 cluster 權限。每個資料集的索引存在且有資料，`time_field` 是 date；設定中的欄位不存在時只警告。不寫入任何資料 |
| 5 stdio | 同上，且要在 `--steps` 指定 | `docker run -i --rm es-mcp:dev`：initialize、tools/list 與 `datasets.yaml` 相符、`get_field_catalog` 有欄位，stdout 只有 JSON-RPC |
| 6 HTTP | `--mcp-url` 或 `--k8s-namespace` | `/healthz` 回 `ok`，tools/list 成功。有 `--mcp-token-file`：沒有 token 的請求要回 401 |
| 7 模型 | `--llm-url`、`--llm-model` | `/v1/models` 有該模型且 `max_model_len` ≥ 65536；模型以 `tool_calls` 呼叫 `get_field_catalog`，參數符合 es-mcp 的 schema（沿用 5 或 6 的 tools/list，都沒執行時自動加 5）。有部署 Open WebUI 時從它的容器連線 |
| 8 client | `--clients`、`--skills` | 每個 client 連得到 es-mcp，並列出所有 Skill；Hermes 與 Open WebUI 另外比對工具清單 |

有 `--compose-dir` 或 `--k8s-namespace` 時，第 4 步在部署好的 es-mcp 容器內執行。

### 離線重新建置與測試

```bash
cd elastic-stack-mcp/es-mcp
export ES_MCP_OFFLINE=1          # 使用已載入的 es-mcp:deps，建置時停用網路
scripts/dev.sh test
scripts/dev.sh image
scripts/dev.sh e2e               # 只用它自己啟動的測試 ES，不要指向正式叢集
scripts/dev.sh e2e-clients       # 另需 clients 群組的映像；模擬主機以特權容器執行
scripts/dev.sh e2e-k8s           # 同上
```

distroless 在內部 registry 名稱不同時加 `ES_MCP_RUNTIME_IMAGE=registry.internal/distroless/cc-debian13:nonroot`。
修改 `Cargo.toml` 或 `Cargo.lock` 後離線建置會失敗，要回聯網端重新下載。
