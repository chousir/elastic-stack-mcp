# pipelines

Pipeline 是一份 Markdown workflow：把一類分析工作拆成固定步驟，每一步指定用哪個 es-mcp 工具與 Skill，並規定輸出格式。
模型照著執行；領域知識放在 pipeline，通用查詢技巧放在 [`skills/elastic-query-basics`](../skills/elastic-query-basics/SKILL.md)。

## 目錄結構

```text
pipelines/
└── <pipeline 名稱>/        小寫英數字與 -
    └── workflow.md
```

## workflow.md 必備段落

依序使用以下二級標題（`scripts/check.py` 檢查）：

| 段落 | 內容 |
| :--- | :--- |
| `## 目的` | 回答什麼問題、適用情境 |
| `## 輸入` | 參數名稱、格式、預設值與上限 |
| `## 使用工具與 Skill` | 表格列出工具（必須是 es-mcp 註冊的工具）與 Skill |
| `## 步驟` | 編號步驟；每步寫明工具、參數、判斷條件與下一步 |
| `## 輸出格式` | 標準輸出範本 |
| `## 資料注意事項` | 這類資料的欄位與陷阱 |

## 撰寫規則

- 工具名稱寫在反引號中，必須是 es-mcp 實際註冊的工具。
- ` ```esql ` 區塊會由 `es-mcp/scripts/dev.sh e2e` 在 ES 9.4.2 測試資料上執行，必須通過護欄且能執行；
  範例值使用測試資料中存在的值。只示意結構、不能執行的查詢用 ` ```text `。
- 時間範圍寫在工具參數，不寫在查詢中。
- repo 內的路徑必須存在。
