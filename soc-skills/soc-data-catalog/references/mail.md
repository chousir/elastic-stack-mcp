# mail（`mail-rollover-*`）

SMTP 交易。`smtp.*` 是 SMTP 信封，`email.*` 是 MIME 解析後的郵件標頭。
（是否含 POP3/IMAP 待確認：用 `inspect_field_values` 查 `event_type`。）

| 欄位 | 型別 | 說明 |
|---|---|---|
| `smtp.helo` | keyword | HELO/EHLO 宣告的主機名 |
| `smtp.mail_from` | keyword | 信封寄件者，含角括號，例如 `<a@example.com>` |
| `smtp.rcpt_to` | keyword（**多值**） | 信封收件者。計數用 `MV_COUNT(smtp.rcpt_to)` |
| `email.status` | keyword | MIME 解析狀態，`PARSE_DONE` 為正常 |
| `email.from` | keyword | From 標頭（可偽造，與 `smtp.mail_from` 不一致值得注意） |
| `email.to` / `email.cc` | keyword（多值） | 標頭收件者 |
| `email.subject` | keyword | 主旨（需在 Suricata 設定 extract 才有；攻擊者可控） |
| `email.attachment` | keyword（多值） | 附件檔名 |
| `email.x_mailer` | keyword | 寄信程式 |
| `email.url` | keyword（多值） | 本文中的 URL（需開啟） |

## 判讀要點

- `smtp.helo` 與來源 IP 反查不符、`email.from` 與 `smtp.mail_from` 網域不同 → 偽冒跡象。
- 附件副檔名 `.exe`、`.scr`、`.js`、`.vbs`、`.iso`、`.lnk`、雙副檔名（`invoice.pdf.exe`）高風險。
- 單一來源短時間大量不同收件者 → 垃圾信或釣魚群發。
