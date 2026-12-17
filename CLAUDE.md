# CLAUDE.md

## 專案

自寫 Elastic MCP Server（`es-mcp/`，Rust）＋ Skill（`skills/`：通用 Skill；`examples/<名稱>/`：`datasets.yaml` 範例與其 `pipeline-*`）＋ airgap 交付（`scripts/`）。

## 固定前提

- Elastic 9.4.2，**Basic 免費授權**：不用 Agent Builder、AI Assistant、付費 connector、`elastic` CLI、官方 Elastic MCP 映像。
- 資料集、欄位說明與關聯鍵由使用者寫在 `datasets.yaml`，程式與映像不內建任何資料集。Suricata 只是範例之一（`examples/suricata/`，原生 EVE 欄位 `src_ip`，不是 `source.ip`）。
- es-mcp 只有 6 個唯讀工具，查詢只用 ES|QL，不提供 DSL；同一映像支援 stdio 與 Streamable HTTP（`ES_MCP_TRANSPORT`）。
- MCP 與 Skill 不綁定模型；client：opencode、Open WebUI、Hermes，都在容器內執行。
- ES 只用唯讀 API key（key 的 `role_descriptors` 為 `"cluster": []`，不設期限），不支援帳號密碼。
- `ES_CA_CERT` 有設定就驗證 ES 憑證，未設定則不驗證並警告。
- 文件與回覆使用繁體中文（台灣用語）。

## 開發

- **所有建置與測試在 Docker 執行，不在本機跑 cargo**：`es-mcp/scripts/dev.sh fmt|check|test|e2e|e2e-clients|image`。
  - `test`：`scripts/check.py` ＋ fmt、clippy `-D warnings`、單元、wiremock 與 stdio 測試。
  - `e2e`：ES 9.4.2 端對端，以 `examples/` 的兩份設定執行所有工具，並執行範例 Skill 中所有 ` ```esql ` 區塊。
  - `e2e-clients`：無外網環境中以假模型驅動 opencode 與 Hermes 呼叫 es-mcp，並測試 `verify-offline.sh` 與 `docs/setup.md` 的 API。
- 規則能用程式當閘門，就寫進 `scripts/check.py` 或 Rust 測試，並從文件刪除該條規則。
- 程式碼與文件不寫多餘註解；不寫預測類內容（之後、下一步、Phase N、將來）。
- 模型寫的 ES|QL 由 `src/esql_guard.rs` 檢查；拒絕時用 `Rejection { rule }`，訊息說明怎麼改。
- 工具邏輯放 `src/tools/`（不依賴 MCP）；`src/mcp.rs` 只做註冊、稽核、metrics。
- 工具錯誤以 `isError: true` 的結果回傳；資料內容一律經過 `formatter.rs`（跳脫、截斷、`UNTRUSTED_DATA`）。
- ES|QL 走 async API；時間窗與關聯值的預先過濾用 DSL `filter` 注入；列數上限用結尾 `| LIMIT n`；輸出受 `limits` 限制。
- 程式產生的查詢：使用者的值走 ES|QL `params`，欄位先用 `_field_caps` 確認，比對條件依欄位型別產生；多值欄位用 `MV_CONTAINS`。
- 新增 ES|QL 指令到白名單前，先確認不會讀其他索引或呼叫 inference。
- 時間處理用 `jiff`（rmcp 已關閉 `chrono`）。
