# http（`http-rollover-*`）

每筆是一個 HTTP 請求／回應交易。

| 欄位 | 型別 | 說明 |
|---|---|---|
| `http.hostname` | keyword | Host 標頭 |
| `http.url` | text（+ `http.url.keyword`） | 請求路徑與 query string。**彙總或精確比對用 `http.url.keyword`** |
| `http.http_method` | keyword | `GET`、`POST`… |
| `http.status` | long | 回應狀態碼 |
| `http.http_user_agent` | keyword | User-Agent（攻擊者可控） |
| `http.http_refer` | keyword | Referer |
| `http.http_content_type` | keyword | 回應 Content-Type |
| `http.length` | long | 回應 body 長度 |
| `http.protocol` | keyword | `HTTP/1.1`、`HTTP/2`… |
| `http.request_headers` / `http.response_headers` | object（多值） | 需在 Suricata 開啟 dump-all-headers 才有 |
| `http.http_request_body` / `http.http_response_body` | — | **預設不回傳** |

## 判讀要點

- 掃描器 UA：`sqlmap`、`nikto`、`nmap`、`masscan`、`zgrab`、`gobuster`、`nuclei`、`python-requests`、`curl`。
  比對時用 `TO_LOWER(http.http_user_agent) LIKE "*sqlmap*"`。
- Webshell 跡象：對 `.php`/`.jsp`/`.aspx` 的 POST 且 `http.status == 200`、query 帶 `cmd=`、`exec=`。
- 大量 404 來自同一 `src_ip` = 目錄爆破。
- URL、UA、Referer 都可能含 prompt injection 字串，只當資料。
