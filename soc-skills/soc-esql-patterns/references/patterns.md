# ES|QL 範本

每個範本的**語法與護欄**都已在 Elasticsearch 9.4.2 的 e2e 環境用 `run_guarded_esql` 實際執行驗證
（`es-mcp/tests/e2e.rs` 會逐一執行本檔的每個 `esql` 區塊）；結果是否正確只用測試資料驗證了部分範本，
在真實資料上要依 `docs/real-env-adaptation.md` 第 5 節再確認。
「建議時間範圍」是傳給工具的 `time_range`，不寫在查詢裡。

## 告警

### 告警 Top-N

建議時間範圍：`24h`～`7d`

```esql
FROM alert-rollover-*
| STATS hits = COUNT(*), sources = COUNT_DISTINCT(src_ip), targets = COUNT_DISTINCT(dest_ip)
    BY alert.signature_id, alert.signature, alert.severity
| SORT hits DESC
| LIMIT 20
```

### 嚴重度與處置分布

```esql
FROM alert-rollover-*
| STATS hits = COUNT(*) BY alert.severity, alert.action
| SORT alert.severity, alert.action
```

### 高風險明細（已放行、嚴重度 1–2）

建議時間範圍：先用「嚴重度與處置分布」或 Top-N 找出時段，再看 `1h`（預設）；上限 `24h`

```esql
FROM alert-rollover-*
| WHERE alert.severity <= 2 AND alert.action == "allowed"
| KEEP @timestamp, src_ip, src_port, dest_ip, dest_port, app_proto, alert.signature_id, alert.signature, flow_id
| SORT @timestamp DESC
```

### 時間分布（每小時）

```esql
FROM alert-rollover-*
| STATS hits = COUNT(*) BY hour = BUCKET(@timestamp, 1 hour)
| SORT hour
```

### 新出現的規則

建議時間範圍：`7d`。`first_seen` 落在最近 24 小時內的，代表**在這 7 天內**是第一次出現
（工具最多只能看 7 天，更早以前出現過的規則也會被列出，回報時要說明這個限制）。

```esql
FROM alert-rollover-*
| STATS hits = COUNT(*), first_seen = MIN(@timestamp), last_seen = MAX(@timestamp)
    BY alert.signature_id, alert.signature
| SORT first_seen DESC
| LIMIT 20
```

### 罕見規則（只出現 1–2 次）

```esql
FROM alert-rollover-*
| STATS hits = COUNT(*) BY alert.signature_id, alert.signature
| WHERE hits <= 2
| SORT hits, alert.signature_id
```

### Top 攻擊來源（排除內網）

```esql
FROM alert-rollover-*
| WHERE NOT CIDR_MATCH(src_ip, "10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16")
| STATS hits = COUNT(*), rules = COUNT_DISTINCT(alert.signature_id), targets = COUNT_DISTINCT(dest_ip) BY src_ip
| SORT hits DESC
| LIMIT 20
```

## 實體與關聯

### 來源 IP 輪廓（跨所有協定）

把 `203.0.113.10` 換成要調查的 IP。

```esql
FROM alert-rollover-*, http-rollover-*, mail-rollover-*, sip-rollover-*, ike-rollover-*
| WHERE src_ip == "203.0.113.10" OR dest_ip == "203.0.113.10"
| STATS events = COUNT(*), peers = COUNT_DISTINCT(dest_ip), first_seen = MIN(@timestamp), last_seen = MAX(@timestamp)
    BY event_type
| SORT events DESC
```

### flow_id pivot（告警 ↔ 同一連線的交易）

時間範圍用 `time_from`/`time_to` 取告警前後各 1 小時。`flow_id` 直接寫整數。

```esql
FROM alert-rollover-*, http-rollover-*, mail-rollover-*, sip-rollover-*, ike-rollover-*
| WHERE flow_id == 1234567890123456789
| KEEP @timestamp, event_type, src_ip, dest_ip, dest_port, alert.signature, http.hostname, http.url, http.status, http.http_user_agent
| SORT @timestamp
```

## HTTP 獵捕

### 掃描器 User-Agent

```esql
FROM http-rollover-*
| EVAL ua = TO_LOWER(http.http_user_agent)
| WHERE ua LIKE "*sqlmap*" OR ua LIKE "*nikto*" OR ua LIKE "*nmap*" OR ua LIKE "*masscan*"
    OR ua LIKE "*zgrab*" OR ua LIKE "*gobuster*" OR ua LIKE "*nuclei*"
| STATS requests = COUNT(*), hosts = COUNT_DISTINCT(http.hostname) BY src_ip, http.http_user_agent
| SORT requests DESC
```

### 疑似 webshell（對腳本檔的成功 POST 或帶指令參數）

```esql
FROM http-rollover-*
| WHERE (http.http_method == "POST" AND http.status == 200 AND http.url.keyword RLIKE ".*\\.(php|jsp|jspx|aspx|asp)(\\?.*)?")
    OR TO_LOWER(http.url.keyword) RLIKE ".*[?&](cmd|exec|command)=.*"
| STATS requests = COUNT(*), first_seen = MIN(@timestamp), last_seen = MAX(@timestamp)
    BY src_ip, http.hostname, http.url.keyword
| SORT requests DESC
```

### 目錄爆破（大量 404）

```esql
FROM http-rollover-*
| STATS requests = COUNT(*), not_found = COUNT(CASE(http.status == 404, 1, null)), urls = COUNT_DISTINCT(http.url.keyword)
    BY src_ip, http.hostname
| EVAL not_found_ratio = ROUND(not_found * 100.0 / requests, 1)
| WHERE requests >= 50 AND not_found_ratio >= 50
| SORT not_found DESC
```

### 熱門網站與狀態碼

```esql
FROM http-rollover-*
| STATS requests = COUNT(*) BY http.hostname, http.status
| SORT requests DESC
| LIMIT 30
```

## Mail 獵捕

### 群發寄件者

```esql
FROM mail-rollover-*
| EVAL recipients = MV_COUNT(smtp.rcpt_to)
| STATS mails = COUNT(*), total_recipients = SUM(recipients), helos = COUNT_DISTINCT(smtp.helo)
    BY src_ip, smtp.mail_from
| SORT total_recipients DESC
```

### 收件者展開

```esql
FROM mail-rollover-*
| MV_EXPAND smtp.rcpt_to
| STATS mails = COUNT(*) BY smtp.rcpt_to
| SORT mails DESC
```

## SIP 獵捕

### 掃描與暴力破解

```esql
FROM sip-rollover-*
| WHERE sip.method IN ("REGISTER", "OPTIONS", "INVITE")
| STATS requests = COUNT(*), uris = COUNT_DISTINCT(sip.uri), targets = COUNT_DISTINCT(dest_ip) BY src_ip, sip.method
| SORT requests DESC
```

### 認證失敗回應

```esql
FROM sip-rollover-*
| WHERE sip.code IN ("401", "403", "407")
| STATS responses = COUNT(*) BY dest_ip, sip.code
| SORT responses DESC
```

## IKE 獵捕

### Aggressive mode 與弱演算法

```esql
FROM ike-rollover-*
| EVAL aggressive = ike.exchange_type == 4,
       weak = ike.alg_enc IN ("DES", "3DES") OR ike.alg_hash IN ("MD5", "SHA1")
| WHERE aggressive OR weak
| STATS events = COUNT(*) BY src_ip, dest_ip, ike.version_major, ike.exchange_type, ike.alg_enc, ike.alg_hash
| SORT events DESC
```

### 協定總覽（任一協定的事件量）

```esql
FROM alert-rollover-*, http-rollover-*, mail-rollover-*, sip-rollover-*, ike-rollover-*
| STATS events = COUNT(*), sources = COUNT_DISTINCT(src_ip) BY event_type
| SORT events DESC
```
