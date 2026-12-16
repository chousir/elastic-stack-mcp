# Open WebUI

Open WebUI v0.14.0，只支援 MCP Streamable HTTP。啟動與 token 見 [docs/setup.md](../../docs/setup.md) 的 E3。

1. Admin Settings → Connections → 新增 OpenAI API：URL 填 `$VLLM_BASE_URL`，有 key 時填入。
2. Admin Settings → External Tools → 新增：

   | 欄位 | 值 |
   | :--- | :--- |
   | Type | `MCP (Streamable HTTP)` |
   | URL（單機 compose） | `http://es-mcp:8080/mcp` |
   | URL（K8s） | `http://es-mcp.soc.svc:8080/mcp` |
   | Auth | Bearer，填入 `tokens` 中 `openwebui:` 那一行的 token |

3. Workspace → Skills → Import `packages/skills/` 中的每個 zip（通用 Skill 與 pipeline）。
4. 把這些 Skill 與 es-mcp 工具掛到分析用的 Model。

URL 的 host 必須在 es-mcp 的 `ES_MCP_ALLOWED_HOSTS`，否則回 403。
