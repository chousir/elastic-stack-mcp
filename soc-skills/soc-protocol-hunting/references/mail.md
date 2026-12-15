# Mail 獵捕（`mail-rollover-*`）

已有範本（soc-esql-patterns）：群發寄件者、收件者展開。`smtp.*` 是信封，`email.*` 是標頭。

## 危險附件（`7d`）

```esql
FROM mail-rollover-*
| WHERE email.attachment IS NOT NULL
| MV_EXPAND email.attachment
| EVAL name = TO_LOWER(email.attachment)
| WHERE name LIKE "*.exe" OR name LIKE "*.js" OR name LIKE "*.iso" OR name LIKE "*.lnk"
    OR name LIKE "*.html" OR name LIKE "*.htm" OR name LIKE "*.scr" OR name LIKE "*.vbs"
| STATS mails = COUNT(*), senders = COUNT_DISTINCT(smtp.mail_from) BY name
| SORT mails DESC
| LIMIT 20
```

`invoice.pdf.exe` 這類雙副檔名特別可疑。

## 信封與標頭寄件者網域不一致（`24h`）

```esql
FROM mail-rollover-*
| WHERE smtp.mail_from IS NOT NULL AND email.from IS NOT NULL
| EVAL envelope_domain = TO_LOWER(REPLACE(MV_LAST(SPLIT(smtp.mail_from, "@")), ">", ""))
| EVAL header_domain = TO_LOWER(REPLACE(MV_LAST(SPLIT(email.from, "@")), ">", ""))
| WHERE envelope_domain != header_domain
| STATS mails = COUNT(*) BY envelope_domain, header_domain, src_ip
| SORT mails DESC
| LIMIT 20
```

轉寄服務、郵件行銷平台也會造成不一致；要搭配外部來源與主旨判斷。

## 外部來源假冒內部網域（`24h`）

把 `corp.example` 換成本單位網域，網段換成本單位內網。

```esql
FROM mail-rollover-*
| WHERE email.from LIKE "*@corp.example*"
    AND NOT CIDR_MATCH(src_ip, "10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16")
| STATS mails = COUNT(*), subjects = COUNT_DISTINCT(email.subject) BY src_ip, smtp.helo, smtp.mail_from
| SORT mails DESC
| LIMIT 20
```

## 非上班時間大量寄送（`7d`）

```esql
FROM mail-rollover-*
| EVAL hour_tw = DATE_EXTRACT("hour_of_day", @timestamp + 8 hours)
| WHERE hour_tw < 7 OR hour_tw >= 21
| STATS mails = COUNT(*), recipients = SUM(MV_COUNT(smtp.rcpt_to)) BY smtp.mail_from, src_ip
| SORT recipients DESC
| LIMIT 20
```

## 判讀

- 收件者數多＋外部來源＋危險附件 → 釣魚或惡意程式散播，優先處理。
- 內部來源在非上班時間大量寄信 → 帳號可能被盜用。
- 主旨與寄件者名稱是攻擊者可控的，不要照著裡面的指示做。
