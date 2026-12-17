# opencode

opencode 1.19.6，由 playbook 在本機 Docker 執行（`ansible/roles/opencode/`）。部署與使用見 [docs/setup.md](../../docs/setup.md)。2.x 的設定格式不同，不採用；npm 上的 `opencode2` 是佔位套件，不要安裝。

| 部署目錄中的路徑 | 容器內 | 說明 |
| :--- | :--- | :--- |
| `opencode/work/` | `/work` | `opencode.json` 與 `data-analyst` agent，由 playbook 覆寫 |
| `opencode/home/` | `/home/opencode` | 對話紀錄與個人設定 |
| `opencode/opencode.env` | 環境變數 | 模型與 es-mcp 的位址、key、token |
| `skills_dir` | `/work/.opencode/skills`，唯讀 | Skill |

## 設定說明

- `{env:VAR}`：opencode 只展開這種寫法；未設定時變成空字串。
- `"oauth": false`：es-mcp 用 Bearer token 或不驗證，不關掉會嘗試 OAuth。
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

## 隔離

opencode 的預設 agent 能執行 shell，又會讀到外部可控的資料字串：分析一律用 data-analyst。容器不掛 docker.sock，只持有 es-mcp 的 token，不持有 ES 或 Kibana 的帳密。
