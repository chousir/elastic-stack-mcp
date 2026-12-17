# Hermes Agent

Hermes Agent v1.0.1，由 playbook 在本機 Docker 執行（`ansible/roles/hermes/`），保留預設工具，不掛 docker.sock。部署與使用見 [docs/setup.md](../../docs/setup.md)。

| 部署目錄中的路徑 | 容器內 | 說明 |
| :--- | :--- | :--- |
| `hermes/data/` | `/opt/data` | Hermes 會寫入對話、排程、狀態與 `config.yaml`，所以可寫 |
| `hermes/hermes.env` | 環境變數 | 模型與 es-mcp 的位址、key、token |
| `skills_dir` | `/skills`，唯讀 | 由 `config.yaml` 的 `skills.external_dirs` 載入 |

- 工具名稱是 `mcp__es__<工具名>`。
- `context_length` 不可低於 64,000。
- `hermes/data` 不可讓其他使用者寫入，否則 Hermes 拒絕連線模型。
