# 跨協定關聯

| 關聯鍵 | 範圍 | 用法 |
|---|---|---|
| `flow_id` | 同一感測器的同一條連線 | 告警 ↔ 該連線的 http/smtp/sip/ike 交易 |
| `community_id` | 跨感測器、跨工具 | 與防火牆、Zeek 等其他來源比對 |
| `src_ip` / `dest_ip` | 主機層級 | 同一攻擊來源在不同協定的活動 |
| `http.hostname` | 網站 | 同一網站的告警與請求 |
| `smtp.mail_from` / `email.from` | 寄件者 | 同一寄件者的多封信 |
| `ike.init_spi` | 同一次 IKE 協商 | 串起同一 SA 的多個訊息 |

## 工具

| 工具 | 用途 | 參數重點 |
|---|---|---|
| `correlate_by_flow` | 同一條連線在 5 個協定的事件，依時間合併成時間軸 | `key_type`：`flow_id`／`community_id`；`keys`：1～50 個字串；時間預設 24 小時、上限 7 天 |
| `pivot_entity_summary` | 單一實體在 5 個協定的事件數、首末次時間與 Top 關聯對象 | `entity_type`：`ip`（可 CIDR）／`domain`／`email`／`sid`；時間預設 24 小時、上限 7 天 |

工具會自動略過沒有該欄位或沒有資料的協定，並在回覆開頭說明；比對欄位見 `es-mcp/config/protocols.yaml` 的 `entity_fields`。
`email` 會同時比對 `a@b` 與 `<a@b>`，也會比對多值欄位（`smtp.rcpt_to`、`email.to`）。

## 流程

1. 從 alert 取得 `flow_id`、`src_ip`、`dest_ip`、`app_proto`、`@timestamp`。
2. `correlate_by_flow`：keys 用 flow_id 字串原樣，時間範圍取告警前後各 1 小時（`time_from`/`time_to`）。
3. `pivot_entity_summary`：看來源 IP 在其他協定還做了什麼。
4. 查不到時改用 `src_ip` + `dest_ip` + 時間相近（`run_guarded_esql`）；說明這是較弱的關聯。

## 注意

- `flow_id` 只在同一個 Suricata 實例內唯一，重啟或多感測器時可能重複；以時間範圍一起限制。
- `flow_id` 是 64 位元整數。傳給 `correlate_by_flow` 時用字串（`"1234567890123456789"`）；
  寫在 ES|QL 時不加引號：`WHERE flow_id == 1234567890123456789`。兩者都不要四捨五入或改寫。
- 多個索引一起查時，只存在其中一個索引的欄位在另一個索引的列會是空值。
