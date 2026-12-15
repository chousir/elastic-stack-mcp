# alert（`alert-rollover-*`）

Suricata 規則命中事件。一個連線可產生多筆 alert，每筆對應一條規則。

| 欄位 | 型別 | 說明 |
|---|---|---|
| `alert.signature_id` | long | 規則 SID。ET Open 為 2000000–2999999；本地自訂規則通常 1000000–1999999 |
| `alert.rev` | long | 規則版本 |
| `alert.gid` | long | 產生器 ID，一般規則為 1 |
| `alert.signature` | keyword | 規則名稱。ET 前綴代表類別：`ET SCAN`、`ET EXPLOIT`、`ET WEB_SERVER`、`ET MALWARE`、`ET POLICY`、`ET INFO` |
| `alert.category` | keyword | classtype 說明，例如 `Attempted Information Leak` |
| `alert.severity` | long | **1 最嚴重**，3 最輕（與一般直覺相反） |
| `alert.action` | keyword | `allowed`（只偵測）或 `blocked`（IPS 模式已阻擋） |
| `alert.metadata.*` | keyword（多值） | 規則 metadata，例如 `alert.metadata.attack_target`、`alert.metadata.signature_severity`、`alert.metadata.mitre_technique_id` |
| `payload` / `payload_printable` / `packet` | — | 觸發封包內容，**預設不回傳**（大且可能含注入字串） |
| `app_proto` | keyword | 觸發時的應用層協定，可決定要 pivot 到哪個索引 |

## 判讀要點

- `alert.action == "allowed"` 的高嚴重度告警優先處理：代表流量已經通過。
- 同一 SID 短時間大量出現多半是掃描或誤報；**首次出現的 SID** 值得注意（見 soc-esql-patterns 的「新出現的規則」）。
- `ET POLICY`、`ET INFO` 多為政策或資訊性告警，嚴重度通常較低。
- 規則方向：`src_ip` 是**觸發規則的封包來源**，不一定是攻擊者（回應封包觸發的規則方向相反）。
