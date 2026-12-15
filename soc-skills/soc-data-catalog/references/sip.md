# sip（`sip-rollover-*`）

VoIP SIP 信令；請求與回應各為一筆事件。

| 欄位 | 型別 | 說明 |
|---|---|---|
| `sip.method` | keyword | 請求方法：`REGISTER`、`INVITE`、`OPTIONS`、`BYE`… （回應事件沒有） |
| `sip.uri` | keyword | 請求 URI，例如 `sip:100@10.0.0.60` |
| `sip.version` | keyword | `SIP/2.0` |
| `sip.code` | keyword | 回應碼：`200`、`401`、`403`、`404`… （請求事件沒有；**是字串**，比對寫 `"401"`） |
| `sip.reason` | keyword | 回應說明 |
| `sip.request_line` / `sip.response_line` | keyword | 原始首行 |

## 判讀要點

- 大量 `OPTIONS` 或 `REGISTER` 掃過連號分機 → SIP 掃描（SIPVicious 等工具，UA 常為 `friendly-scanner`）。
- 同一來源大量 `REGISTER` 並收到 `401`/`403` → 帳號暴力破解。
- 對外部號碼的大量 `INVITE`、非上班時間 → toll fraud（盜打）。
