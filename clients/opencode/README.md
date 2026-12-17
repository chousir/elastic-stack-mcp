# opencode

opencode 1.19.6（已實測設定載入、`mcp list` 連線、skill 載入與權限規則解析）。2.x 的設定格式不同，不採用；npm 上的 `opencode2` 是佔位套件，不要安裝。

| 檔案 | 用途 |
| :--- | :--- |
| `opencode.remote.json` | HTTP：連單機 compose 或 K8s 的 es-mcp；opencode 在容器內時用這份 |
| `opencode.local.json` | stdio：執行 `docker run -i --rm es-mcp:dev`，只適用於 opencode 直接裝在有 Docker 的主機上 |
| `.opencode/agents/data-analyst.md` | 唯讀分析 agent |

設定步驟見 [docs/setup.md](../../docs/setup.md) 的 E1。`skills/` 與自己的 pipeline Skill，每個目錄都複製到 `.opencode/skills/`，data-analyst 依 `description` 選用 pipeline。

## 環境變數

單機 compose 會自動帶入；其他情況自行設定，不寫進設定檔或 git。

| 變數 | 範本 | 值 |
| :--- | :--- | :--- |
| `VLLM_BASE_URL` | 兩者 | `http://<vllm-host>:8000/v1` |
| `VLLM_API_KEY` | 兩者 | vLLM 沒有設 key 時可不設定 |
| `ES_MCP_URL` | remote | 單機 compose：`http://es-mcp:8080/mcp`；K8s：`https://es-mcp.soc.example/mcp`（Ingress） |
| `ES_MCP_TOKEN` | remote | `tokens` 中 `opencode:` 那一行的 token；多人時每人一組 `opencode-<使用者>:<token>`，刪掉該行並重啟 es-mcp 即撤銷 |
| `NODE_EXTRA_CA_CERTS` | remote | Ingress 使用私有 CA 時，CA 檔路徑 |
| `ES_URL`、`ES_MCP_SECRETS_DIR`、`ES_MCP_DATASETS` | local | ES 位址；內含 `es-api-key` 的目錄；`datasets.yaml` 的絕對路徑 |

local 範本預設不驗證 ES 憑證。要驗證時在 `command` 的 `es-mcp:dev` 之前加入：

```json
"-v", "{env:ES_MCP_SECRETS_DIR}/ca.crt:/run/secrets/ca.crt:ro",
"-e", "ES_CA_CERT=/run/secrets/ca.crt",
```

## 設定說明

- `{env:VAR}`：opencode 只展開這種寫法；未設定時變成空字串。
- `"oauth": false`：es-mcp 用 Bearer token，不關掉會嘗試 OAuth。
- `"timeout": 60000`：`summarize_by_key` 會平行執行多個查詢。
- MCP 工具名稱是 `es_<工具名>`，權限規則用 `es_*` 比對。

data-analyst 的權限依序比對，最後符合的規則生效：

| 權限 | 設定 | 原因 |
| :--- | :--- | :--- |
| `*` | deny | 關閉 shell、編輯、寫檔、網路 |
| `read` | allow（`.env` 除外） | 讀 Skill 目錄中的檔案 |
| `skill` | 只開放 `elastic-query-basics` 與 `pipeline-*` | 新增的 pipeline 不需改 agent |
| `es_*` | allow | es-mcp 工具（全部唯讀） |
| `todowrite`、`question` | allow | 規劃步驟；候選 pipeline 不只一份時由使用者選（`opencode run` 沒有 question 工具，要在訊息中指名 pipeline） |

## 模型

範本使用 `vllm/qwen4`，context 65536。vLLM 啟動參數見 [clients/vllm](../vllm/README.md)。

## 隔離

opencode 能執行 shell，又會讀到外部可控的資料字串：分析一律用 data-analyst；開發時在容器內執行，網路只開放 es-mcp 與 LLM endpoint；client 端只持有 es-mcp 的 token 或唯讀 API key，不持有 Kibana 憑證。
