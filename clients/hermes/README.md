# Hermes Agent

Hermes Agent v1.0.1。設定合併到 `~/.hermes/config.yaml` 的 `mcp_servers`；變數 `${VAR}` 從 `~/.hermes/.env` 或環境變數讀取。

| 範本 | 傳輸 | 適用 |
| :--- | :--- | :--- |
| `config.http.yaml` | Streamable HTTP，Bearer token | Hermes 在 K8s 內，連 `es-mcp` Service |
| `config.stdio.yaml` | stdio，`docker run -i --rm es-mcp:dev` | Hermes 直接跑在有 Docker 的主機上（容器內的 Hermes 沒有 docker） |

`~/.hermes/.env`（權限 0600）：

```bash
ES_MCP_TOKEN=<token-file 中 hermes 那一行的 token>       # HTTP
ES_MCP_SECRETS_DIR=/home/<user>/.config/es-mcp           # stdio：內含 es-api-key、ca.crt
ES_URL=https://<es-host>:9200                            # stdio
```

HTTP 的 token 在 es-mcp 端的 `es-mcp-client-tokens` Secret 中以 `hermes:<token>` 登記。
Skill：把 `skills/elastic-query-basics/` 複製到 `~/.hermes/skills/`。排程分析的提示詞引用 `pipelines/` 中的 workflow。
工具在 Hermes 中的名稱是 `mcp__soc_es__<工具名>`；改設定後在對話中執行 `/reload mcp`。
