# CLAUDE.md

## 專案

SOC AI 分析平台：自寫 Elastic MCP Server（`es-mcp/`，Rust）＋ SOC Skills。規劃書：`suricata_ai_agent_elasticsearch_9_4_2_v3.md`。

## 固定前提

- Elastic 9.4.2，**Basic 免費授權**：不可依賴 Agent Builder、AI Assistant、付費 connector 等付費功能。
- 資料是 Suricata 8.0.8 **原生 EVE 欄位**（`src_ip`，不是 ECS 的 `source.ip`）；索引只有 `alert` / `http` / `mail` / `sip` / `ike` 的 `-rollover-*`。
- MCP 與 Skills 不綁定模型；client 有 Open WebUI、opencode（1.19.6）、Hermes。
- ES 只用唯讀 API key（role `cluster: []`）；寫入 Kibana 只能用另一把 key、只寫 `soc-ai` Space，不提供刪除工具。
- 文件與回覆使用繁體中文（台灣用語）。

## 開發

- **所有建置與測試都在 Docker 執行，不要在本機跑 cargo**：`es-mcp/scripts/dev.sh fmt|check|test|e2e|image`。
  - `check`：快速 clippy，開發時確認能否編譯。
  - `test`：`scripts/check.py`（倉庫規則）＋ fmt、clippy `-D warnings`、單元與 wiremock 測試。
  - `e2e`：docker compose 起 ES 9.4.2，跑 `tests/e2e.rs`，並執行 skills 中所有 esql 區塊。
- 規則能用程式檢查的就寫成檢查，不要只寫在文件裡：
  - 倉庫一致性（README 相依表、環境變數、skill 格式與長度、ECS 對照、eval 工具名、`download.md` 版本）→ `scripts/check.py`。
  - 模型寫的 ES|QL → `src/esql_guard.rs`（拒絕時用 `Rejection { rule }`，訊息要說明怎麼改）。
- 工具邏輯放 `src/tools/`（不依賴 MCP）；`src/mcp.rs` 只做註冊、稽核、metrics。
- 工具錯誤以 `isError: true` 的結果回傳；log 內容一律經過 `formatter.rs`（跳脫、截斷、`UNTRUSTED_LOG_DATA`）。
- ES|QL 一律走 async API；時間窗用 DSL `filter` 注入；列數上限用結尾 `| LIMIT n`；輸出受 `limits` 限制。
- 程式產生的查詢：使用者給的值走 ES|QL `params`，欄位先用 `_field_caps` 確認。多值欄位用 `MV_CONTAINS`（`==`、`IN` 比對不到）。
- 新增 ES|QL 指令到白名單前，先確認不會讀其他索引或呼叫 inference。
- 時間處理用 `jiff`（rmcp 已關閉 `chrono`）。

## 進度

- Phase 0–2 完成：5 個唯讀工具、4 個 skills、opencode 串接、eval 30 題、airgap 下載（`scripts/download.sh`）。
- 尚未完成：接真實叢集（使用者依 `docs/real-env-adaptation.md` 進行）、接模型後實測 opencode 的 MCP 權限規則與 eval。
- 下一步 Phase 3：dashboard 工具與 `soc-dashboard-design`。
