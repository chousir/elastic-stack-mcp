---
name: soc-esql-patterns
description: >
  針對 Suricata EVE 資料撰寫 ES|QL 並透過 run_guarded_esql 執行的規則與範本：Top-N、時間分布、
  罕見值、新出現的規則、跨協定 pivot。需要查詢 alert/http/mail/sip/ike 資料時使用。先讀 soc-data-catalog。
metadata:
  version: 0.1.0
  status: draft # 範本已在 ES 9.4.2 e2e 環境驗證；欄位待真實 mapping 確認
  upstream: https://github.com/elastic/agent-skills (elasticsearch-esql @ c0a85e3)
---

# SOC ES|QL 查詢範本

## 執行方式

用 MCP 工具 `run_guarded_esql`。時間用參數 `time_range`（`"1h"`、`"24h"`、`"7d"`）或含時區的 `time_from`／`time_to`，
不寫在查詢裡；`LIMIT` 可省略。未指定時間時：明細 1 小時、`STATS` 24 小時；上限：明細 24 小時、`STATS` 7 天。
回覆開頭會列出時間範圍與實際執行的 ES|QL，回報時一起附上。

**不合規的查詢會被工具拒絕，錯誤訊息會說明怎麼改，照著修正後重試即可**（索引、指令、KEEP、大欄位、
ECS 欄位、引號、`==`、`CASE`、`LIKE` 萬用字元、時間條件、flow_id 寫法都由工具檢查）。
看到「輸出已截斷」就用 KEEP 減少欄位或改用 STATS；看到「Elasticsearch 警告」表示部分值轉換失敗變成空值。

## 工具不會檢查、要自己注意的語法

1. 沒有 `STATS` 的明細查詢要 `KEEP` 列出需要的欄位。
2. 別名撞到保留字（`first`、`last`、`in`…）時改名，例如 `first_seen`。
3. 時間分桶：`BY t = BUCKET(@timestamp, 1 hour)`。IP 範圍：`CIDR_MATCH(src_ip, "10.0.0.0/8", "192.168.0.0/16")`。
4. 多值欄位（如 `smtp.rcpt_to`）：`==`、`IN` 比對不到多值的事件，要用 `MV_CONTAINS(欄位, "值")`；
   計數用 `MV_COUNT()`，逐值統計先 `MV_EXPAND`。
5. text 欄位（如 `http.url`）精確比對與彙總優先用 `http.url.keyword`（超過 `ignore_above` 的值不在 keyword 中）。
6. 欄位值不確定時先 `inspect_field_values`，不要猜大小寫或寫法。

## 範本

完整範本與說明見 [patterns.md](references/patterns.md)。挑最接近的範本，替換欄位值，其餘結構不要改。

| 情境 | 範本 |
|---|---|
| 哪些規則最常觸發 | 告警 Top-N |
| 已放行的高嚴重度告警 | 高風險明細 |
| 告警量隨時間變化 | 時間分布 |
| 這週才出現的規則 | 新出現的規則 |
| 單一來源做了什麼 | 來源 IP 輪廓 |
| 告警當下的 HTTP 請求 | flow_id pivot |
| 掃描器、webshell、爆破 | HTTP / SIP / mail / IKE 獵捕範本 |

## 查不到資料時

依序檢查：時間範圍是否太短 → 欄位值是否寫錯（用 `inspect_field_values` 確認實際值）→ 欄位是否存在
（`get_field_catalog`）→ 是否查錯索引。不要直接回答「沒有攻擊」。
