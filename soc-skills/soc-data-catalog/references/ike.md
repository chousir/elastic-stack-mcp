# ike（`ike-rollover-*`）

IPsec VPN 的 IKE 金鑰交換。

| 欄位 | 型別 | 說明 |
|---|---|---|
| `ike.version_major` / `ike.version_minor` | long | IKE 版本，1 或 2 |
| `ike.exchange_type` | long | IKEv1：2=Main mode、**4=Aggressive mode**、5=Informational、32=Quick mode；IKEv2：34=IKE_SA_INIT、35=IKE_AUTH |
| `ike.init_spi` / `ike.resp_spi` | keyword | 發起端／回應端 SPI；同一個 SA 協商共用 `init_spi` |
| `ike.role` | keyword | `initiator` / `responder` |
| `ike.alg_enc` / `ike.alg_hash` / `ike.alg_auth` / `ike.alg_dh` | keyword | 選定的演算法 |
| `ike.message_id` | long | 訊息 ID |
| `ike.ikev1.*` / `ike.ikev2.*` | object | 版本專屬細節（例如 `ike.ikev1.client.proposals`、vendor_ids） |

## 判讀要點

- **Aggressive mode（exchange_type 4）** 會洩漏 PSK 雜湊，可被離線破解。
- 弱演算法：`DES`、`3DES`、`MD5`、`SHA1`、DH group 1/2/5。
- 單一來源對多個 VPN 閘道或多種提案反覆嘗試 → VPN 掃描（ike-scan）。
