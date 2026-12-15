# soc-skills

SOC 分析用的 Agent Skills（`SKILL.md` 格式），搭配 es-mcp 的工具使用。Skill 只放知識與流程，不放可執行腳本。

| Skill | 狀態 | 內容 |
| :--- | :--- | :--- |
| `soc-data-catalog` | draft | 5 個索引、欄位意義、ECS ↔ EVE 對照、跨協定關聯 |
| `soc-esql-patterns` | draft | ES\|QL 語法重點與 19 個範本（皆在 ES 9.4.2 e2e 驗證） |
| `soc-alert-triage` | draft | 告警分流：基準比較、新規則、Top 來源、已放行高嚴重度追查、誤報判斷、報告格式 |
| `soc-protocol-hunting` | draft | HTTP／Mail／SIP／IKE 假設驅動獵捕 playbook |

`draft`：欄位依 Suricata 8 EVE 預設輸出撰寫，接上真實叢集後要用 `get_field_catalog` 比對 mapping 再定稿。

## 安裝

| Client | 方式 |
| :--- | :--- |
| Open WebUI | Workspace → Skills → Import（資料夾或 zip），掛到 SOC 專用 Model |
| opencode | 複製到 `.opencode/skills/` 或 `~/.config/opencode/skills/`（見 `docs/opencode.md`） |
| Hermes | 複製到 `~/.hermes/skills/` |

## 修改規則

- 所有 `.md` 中的 ` ```esql ` 區塊會被 `es-mcp/scripts/dev.sh e2e` 逐一執行，改完要跑一次；
  triage 與 hunting 的部分範本還會檢查在測試資料上找得到預期的結果。
- `SKILL.md` 本文控制在約 2,500 字元內（所有 skill 主檔加總 < 15K）。
- `ecs-vs-eve.md` 與 `es-mcp/config/protocols.yaml` 的 `ecs_aliases` 要同步。
- ES|QL 語法重點參考官方 [elastic/agent-skills](https://github.com/elastic/agent-skills)（`elasticsearch-esql`，commit `c0a85e3`，Apache-2.0）。官方 skill 依賴 `elastic` CLI 與 ECS 欄位，不直接使用。
