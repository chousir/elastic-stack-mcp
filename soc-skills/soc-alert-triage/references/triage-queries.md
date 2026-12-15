# Triage 查詢

用 `run_guarded_esql` 執行，時間範圍以工具參數 `time_range` 傳入。這裡的每個 `esql` 區塊都會在 e2e 實際執行。

## 1. 總量與基準（`time_range: "7d"`）

最近 24 小時對比前 6 天的每日平均（工具 STATS 上限 7 天，所以基準是 6 天平均，回報時要說明）。

```esql
FROM alert-rollover-*
| EVAL recent = CASE(@timestamp >= NOW() - 24 hours, 1, 0)
| STATS total = COUNT(*), last_24h = SUM(recent) BY alert.severity
| EVAL prior_daily_avg = ROUND((total - last_24h) / 6.0, 1)
| EVAL ratio = CASE(prior_daily_avg > 0, ROUND(last_24h / prior_daily_avg, 2), null)
| KEEP alert.severity, last_24h, prior_daily_avg, ratio
| SORT alert.severity
```

`ratio` 為空表示前 6 天沒有這個嚴重度（新出現）。

## 2. 規則

Top 規則用 soc-esql-patterns 的「告警 Top-N」（`24h`），新規則用「新出現的規則」（`7d`）。
單一規則前後比較：

```esql
FROM alert-rollover-*
| EVAL recent = CASE(@timestamp >= NOW() - 24 hours, 1, 0)
| STATS total = COUNT(*), last_24h = SUM(recent), sources = COUNT_DISTINCT(src_ip)
    BY alert.signature_id, alert.signature
| EVAL prior_daily_avg = ROUND((total - last_24h) / 6.0, 1)
| WHERE last_24h > 0
| SORT last_24h DESC
| LIMIT 20
```

## 3. Top 來源與放行／阻擋比例（`24h`）

```esql
FROM alert-rollover-*
| EVAL is_blocked = CASE(alert.action == "blocked", 1, 0)
| STATS hits = COUNT(*), blocked = SUM(is_blocked), signatures = COUNT_DISTINCT(alert.signature_id),
    targets = COUNT_DISTINCT(dest_ip) BY src_ip
| EVAL blocked_pct = ROUND(blocked * 100.0 / hits, 1)
| SORT hits DESC
| LIMIT 20
```

## 4. 嚴重度 1 且已放行（`24h`）

每組先彙總，再取一個 flow_id 給 `correlate_by_flow`：

```esql
FROM alert-rollover-*
| WHERE alert.severity == 1 AND alert.action == "allowed"
| STATS hits = COUNT(*), first_seen = MIN(@timestamp), last_seen = MAX(@timestamp), example_flow = MAX(flow_id)
    BY src_ip, dest_ip, alert.signature_id, alert.signature
| SORT hits DESC
| LIMIT 30
```

需要全部 flow_id 時，用明細（建議 `1h`，鎖定上面查到的時段）：

```esql
FROM alert-rollover-*
| WHERE alert.severity == 1 AND alert.action == "allowed"
| KEEP @timestamp, flow_id, src_ip, dest_ip, dest_port, app_proto, alert.signature_id
| SORT @timestamp DESC
| LIMIT 50
```

接著呼叫：

- `correlate_by_flow`：`{"key_type": "flow_id", "keys": ["<flow_id 原樣>"], "time_from": "<告警時間 - 1h>", "time_to": "<告警時間 + 1h>"}`
- `pivot_entity_summary`：`{"entity_type": "ip", "value": "<src_ip>", "time_range": "24h"}`
