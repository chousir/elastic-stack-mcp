# Hermes Agent

Hermes Agent v1.0.1，在容器內執行，保留預設工具，只掛載 `~/.hermes`，不掛 docker.sock。設定步驟見 [docs/setup.md](../../docs/setup.md) 的 E2。

`config.http.yaml` 的內容放進 `~/.hermes/config.yaml`，`${VAR}`（含 `model` 區塊）從 `~/.hermes/.env` 讀取：

| 變數 | 值 |
| :--- | :--- |
| `VLLM_BASE_URL` | `http://<vllm-host>:8000/v1` |
| `VLLM_API_KEY` | vLLM 的 key；沒有時填任意值（未設定時會原樣送出 `${VLLM_API_KEY}`） |
| `ES_MCP_URL` | 單機 compose：`http://es-mcp:8080/mcp`；K8s：`http://es-mcp.soc.svc:8080/mcp` |
| `ES_MCP_TOKEN` | es-mcp 的 `tokens` 中 `hermes:` 那一行的 token |

- 工具名稱是 `mcp__es__<工具名>`；改設定後在對話中執行 `/reload mcp`。
- `context_length` 不可低於 64,000。
- `~/.hermes` 不可讓其他使用者寫入，否則 Hermes 拒絕連線模型。

## Skill

`skills/` 與自己的 pipeline Skill，每個目錄都放進 `~/.hermes/skills/`，互動與排程都依 `description` 選用。排程可加 `--skill` 固定使用某份：

```bash
hermes cron create --skill pipeline-ip-cross-protocol "0 9 * * *" "分析 203.0.113.10 過去 24 小時的活動"
```
