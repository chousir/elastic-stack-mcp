# ECS 名稱 → 實際 EVE 欄位

模型最常猜錯的 ECS 名稱。左欄寫在 ES|QL 會被 `run_guarded_esql` 拒絕（規則 `ecs_field`），請改用右欄。
本表與 `es-mcp/config/protocols.yaml` 的 `ecs_aliases` 一致，修改時兩邊一起改。

| 不要用（ECS） | 改用（EVE） |
|---|---|
| `source.ip` / `destination.ip` | `src_ip` / `dest_ip` |
| `source.port` / `destination.port` | `src_port` / `dest_port` |
| `network.transport` | `proto` |
| `network.protocol` | `app_proto` |
| `network.community_id` | `community_id` |
| `url.full` / `url.original` / `url.path` | `http.url`（彙總用 `http.url.keyword`） |
| `url.domain` | `http.hostname` |
| `user_agent.original` | `http.http_user_agent` |
| `http.request.method` | `http.http_method` |
| `http.response.status_code` | `http.status` |
| `rule.id` / `rule.name` / `rule.category` | `alert.signature_id` / `alert.signature` / `alert.category` |
| `event.severity` | `alert.severity`（1 最嚴重） |
| `event.action` | `alert.action` |
| `email.from.address` / `email.to.address` | `email.from` / `email.to` |

其他常見差異：

- 時間只有 `@timestamp`（沒有 `event.created`、`event.ingested`）。
- 事件種類是 `event_type`（不是 `event.kind`、`event.category`）。
- 沒有 `host.name`、`observer.*`；感測器名稱若有，在 `host`。
