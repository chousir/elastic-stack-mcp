# skills

本目錄放通用 Skill；pipeline Skill 依資料集撰寫，範例在 `examples/suricata/skills/`。每個目錄是一個 Skill：`<名稱>/SKILL.md`。client 依 frontmatter 的 `description` 決定何時載入。

| 類別 | 目錄名稱 | 內容 |
| :--- | :--- | :--- |
| 通用 Skill | 不以 `pipeline-` 開頭 | 通用查詢技巧，不含特定協定或資安知識 |
| pipeline Skill | `pipeline-<名稱>` | 一類分析工作的固定步驟、使用的 es-mcp 工具、輸出格式與領域知識 |

新增的 Skill 放進 `skills_dir` 即可使用，不需修改 agent 設定；各 client 的生效時機見 [docs/setup.md](../docs/setup.md) 的「新增 pipeline」。

## 選用規則

1. 使用者指名 pipeline 時，用該份。
2. 沒指名時，依 `description` 選出符合的一份。
3. 兩份以上符合或都不符合時，用 question 工具列出候選讓使用者選，不自行猜。
   client 沒有 question 工具時以文字列出候選並等待回覆；排程等無人回覆的情境，回報候選後停止。

## 共同規則

- `description` 寫到能和其他 Skill 區分。
- ` ```esql ` 區塊會由 `es-mcp/scripts/dev.sh e2e` 在 ES 9.4.2 測試資料上執行；範例值使用測試資料中存在的值。
  只示意結構、不能執行的查詢用 ` ```text `。
- 查詢中使用者給的值寫成 `?名稱`，區塊下一行寫 `` 參數：`{"名稱": 範例值}` ``（JSON）。e2e 以範例值執行，`scripts/check.py` 檢查兩邊的名稱一致。

## pipeline Skill

`description` 寫明適用情境、需要的輸入、時間範圍上限。內文依序使用以下二級標題：

| 段落 | 內容 |
| :--- | :--- |
| `## 目的` | 回答什麼問題、適用情境 |
| `## 輸入` | 參數名稱、格式、預設值與上限 |
| `## 使用工具與 Skill` | 表格列出 es-mcp 工具與其他 Skill |
| `## 步驟` | 編號步驟；每步寫明工具、參數、判斷條件與下一步 |
| `## 輸出格式` | 標準輸出範本 |
| `## 資料注意事項` | 這類資料的欄位與陷阱 |

- 步驟中要用到其他 Skill 時寫明「這一步先載入 `<skill 名稱>`」。
- 時間範圍寫在工具參數，不寫在查詢中。
