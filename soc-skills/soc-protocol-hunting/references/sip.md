# SIP 獵捕（`sip-rollover-*`）

已有範本（soc-esql-patterns）：掃描與暴力破解、認證失敗回應。請求與回應各為一筆事件；
回應事件的 `src_ip` 是 SIP 伺服器，`dest_ip` 才是發起者。

## 一對多（`24h`）

同一來源對很多目的或很多分機 → 掃描。

```esql
FROM sip-rollover-*
| WHERE sip.method IS NOT NULL
| STATS requests = COUNT(*), targets = COUNT_DISTINCT(dest_ip), uris = COUNT_DISTINCT(sip.uri) BY src_ip, sip.method
| WHERE targets >= 5 OR uris >= 10
| SORT uris DESC
| LIMIT 20
```

## REGISTER 失敗率（`24h`）

```esql
FROM sip-rollover-*
| WHERE sip.code IN ("401", "403")
| STATS failures = COUNT(*), first_seen = MIN(@timestamp), last_seen = MAX(@timestamp) BY attacker = dest_ip, server = src_ip
| SORT failures DESC
| LIMIT 20
```

`401` 是正常的認證挑戰；同一來源短時間內大量 `401`／`403` 才是暴力破解。

## 打國際或付費號碼（`7d`）

URI 以 `00`、`+` 或國際冠碼開頭的 INVITE（依本單位撥號規則調整）。

```esql
FROM sip-rollover-*
| WHERE sip.method == "INVITE" AND (sip.uri LIKE "sip:00*" OR sip.uri LIKE "sip:+*" OR sip.uri LIKE "sip:002*")
| EVAL hour_tw = DATE_EXTRACT("hour_of_day", @timestamp + 8 hours)
| STATS calls = COUNT(*), numbers = COUNT_DISTINCT(sip.uri), night_calls = SUM(CASE(hour_tw < 7 OR hour_tw >= 21, 1, 0)) BY src_ip
| SORT calls DESC
| LIMIT 20
```

## OPTIONS 掃描與掃描器 UA

```esql
FROM sip-rollover-*
| WHERE sip.method == "OPTIONS"
| STATS probes = COUNT(*), targets = COUNT_DISTINCT(dest_ip) BY src_ip
| SORT targets DESC
| LIMIT 20
```

User-Agent 欄位依 Suricata 設定而異（例如 `sip.user_agent` 或標頭欄位）：先用
`get_field_catalog`（`protocol: "sip"`）確認，有的話找 `friendly-scanner`、`sipvicious`、`sipcli`、`VaxSIPUserAgent`。
