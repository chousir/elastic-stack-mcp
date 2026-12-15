# Open WebUI

Open WebUI v0.14.0，只支援 MCP Streamable HTTP，連 K8s 內的 es-mcp。

1. es-mcp 端：在 `es-mcp-client-tokens` Secret 登記 `openwebui:<token>`（token 至少 32 字元），重啟 Pod。
2. Admin Settings → External Tools → 新增：

   | 欄位 | 值 |
   | :--- | :--- |
   | Type | `MCP (Streamable HTTP)` |
   | URL | `http://es-mcp.soc.svc:8080/mcp` |
   | Auth | Bearer，填入上述 token |

3. Workspace → Skills → Import `packages/skills/elastic-query-basics.zip`，掛到分析用的 Model。
4. 該 Model 的 system prompt 放入要使用的 pipeline，例如 `pipelines/example-security-analysis/workflow.md` 的內容。

URL 的 host 必須在 es-mcp 的 `ES_MCP_ALLOWED_HOSTS`，否則回 403。
