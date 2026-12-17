# Open WebUI

Open WebUI v0.14.0，由 playbook 部署到本機 Docker 或 K8s（`ansible/roles/webui/`），只支援 MCP Streamable HTTP。部署與使用見 [docs/setup.md](../../docs/setup.md)。

| 內容 | 設定方式 |
| :--- | :--- |
| 模型服務、es-mcp 連線、第一個管理員 | 環境變數 |
| Skill、模型「資料分析」（`data-analyst`，掛好 Skill 與 es-mcp 工具） | playbook 以管理員身分呼叫 API 匯入；Skill 存在 Open WebUI 的資料庫，不能用掛載 |

- `webui_persistent_config: false` 時，網頁 Admin Settings 的修改在容器重啟後還原，一律以 `main.yml` 為準；使用者、對話、Skill 與模型不受影響。
- 「資料分析」已存在時，playbook 只補上缺少的 Skill 與工具，並更新底層模型名稱，不覆寫在網頁改過的提示詞與參數。
- 從 `skills_dir` 刪除的 Skill 不會從 Open WebUI 移除，到 Workspace → Skills 手動刪除。
