# IKE 獵捕（`ike-rollover-*`）

已有範本（soc-esql-patterns）：Aggressive mode 與弱演算法。演算法欄位的實際寫法依 Suricata 版本而異，
比對前先用 `inspect_field_values` 看 `ike.alg_enc`、`ike.alg_hash`、`ike.alg_dh` 的值。

## 弱演算法組合（`7d`）

```esql
FROM ike-rollover-*
| EVAL enc = TO_UPPER(ike.alg_enc), hash = TO_UPPER(ike.alg_hash), dh = TO_UPPER(ike.alg_dh)
| EVAL weak = (enc LIKE "*DES*" AND NOT enc LIKE "*AES*") OR hash LIKE "*MD5*"
    OR dh LIKE "*768*" OR dh LIKE "*1024*"
| WHERE weak
| STATS negotiations = COUNT(*), clients = COUNT_DISTINCT(src_ip) BY gateway = dest_ip, enc, hash, dh, ike.exchange_type
| SORT negotiations DESC
| LIMIT 20
```

DH group 1 = MODP 768、group 2 = MODP 1024。弱演算法若在閘道端被接受（回應端），代表閘道設定要改。

## 多來源協商與 VPN 掃描（`24h`）

```esql
FROM ike-rollover-*
| STATS negotiations = COUNT(*), clients = COUNT_DISTINCT(src_ip), aggressive = SUM(CASE(ike.exchange_type == 4, 1, 0))
    BY dest_ip, ike.version_major
| SORT clients DESC
| LIMIT 20
```

```esql
FROM ike-rollover-*
| STATS negotiations = COUNT(*), gateways = COUNT_DISTINCT(dest_ip) BY src_ip
| WHERE gateways >= 3 OR negotiations >= 50
| SORT gateways DESC
| LIMIT 20
```

## Vendor ID 指紋與 IKEv2 notify

`ike.ikev1.vendor_ids`（多值）可辨識 VPN 產品與掃描工具；`ike.ikev2.notify` 可看到
`INVALID_KE_PAYLOAD`、`NO_PROPOSAL_CHOSEN`、`AUTHENTICATION_FAILED` 等異常。欄位是否存在依部署而定，
先用 `get_field_catalog`（`field_pattern: "ike.ikev*"`）確認，再用 `inspect_field_values` 看 Top 值。

## 判讀

- Aggressive mode（4）＋PSK → PSK 雜湊可被離線破解，閘道應停用。
- 單一來源對多個閘道或大量協商 → ike-scan 一類掃描。
- 不熟悉的 vendor ID 搭配大量協商 → 工具指紋。
