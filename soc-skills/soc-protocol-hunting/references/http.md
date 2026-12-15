# HTTP 獵捕（`http-rollover-*`）

已有範本（soc-esql-patterns）：掃描器 User-Agent、疑似 webshell、目錄爆破（大量 404）、熱門網站與狀態碼。

## 單一來源大量 4xx（`24h`）

```esql
FROM http-rollover-*
| EVAL client_error = CASE(http.status >= 400 AND http.status < 500, 1, 0)
| STATS requests = COUNT(*), errors = SUM(client_error), hosts = COUNT_DISTINCT(http.hostname) BY src_ip
| EVAL error_pct = ROUND(errors * 100.0 / requests, 1)
| WHERE errors >= 20 AND error_pct >= 50
| SORT errors DESC
| LIMIT 20
```

## POST 到罕見網站（`7d`）

只有 1–2 個來源 POST 過的網站，可能是 C2 或資料外洩。

```esql
FROM http-rollover-*
| WHERE http.http_method == "POST"
| STATS posts = COUNT(*), sources = COUNT_DISTINCT(src_ip), first_seen = MIN(@timestamp) BY http.hostname
| WHERE sources <= 2
| SORT posts DESC
| LIMIT 20
```

## 超長、大量編碼或路徑穿越的 URL（`1h`～`24h`）

```esql
FROM http-rollover-*
| EVAL url_len = LENGTH(http.url), encoded = url_len - LENGTH(REPLACE(http.url, "%", ""))
| WHERE url_len > 300 OR encoded >= 15 OR http.url LIKE "*../*" OR http.url LIKE "*%2e%2e*"
| KEEP @timestamp, src_ip, dest_ip, http.hostname, http.url, url_len, encoded
| SORT url_len DESC
| LIMIT 50
```

## 非標準埠的 HTTP（`24h`）

```esql
FROM http-rollover-*
| WHERE dest_port NOT IN (80, 443, 8080, 8000, 8443)
| STATS requests = COUNT(*), sources = COUNT_DISTINCT(src_ip) BY dest_ip, dest_port, http.hostname
| SORT requests DESC
| LIMIT 20
```

## 判讀

- `sqlmap`、`nikto`、`nuclei`、`gobuster` 等 UA → 主動掃描；看同一來源是否有 HTTP 200 的敏感路徑。
- 對 `.php`、`.jsp`、`.aspx` 的 POST 且來源少、狀態 200 → webshell 嫌疑，用 `correlate_by_flow` 看是否有告警。
- 5xx 搭配 `'`、`OR 1=1`、`UNION` 等字串 → SQL injection 嘗試，伺服器可能已出錯。
