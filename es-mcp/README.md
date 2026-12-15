# es-mcp

Suricata 8 × Elasticsearch 9.4.2 的 MCP Server（Rust）。規格見 `../suricata_ai_agent_elasticsearch_9_4_2_v3.md`；相依與 airgap 安裝見 [../README.md](../README.md)。

## 測試與建置（一律用 Docker）

```bash
scripts/dev.sh fmt     # rustfmt（在容器內執行）
scripts/dev.sh check   # 快速 clippy（開發中使用）
scripts/dev.sh test    # fmt 檢查 + clippy + 單元／整合測試（wiremock）
scripts/dev.sh e2e     # 真實 Elasticsearch 9.4.2（Basic）端對端測試，含 soc-skills 所有 ES|QL 範本
scripts/dev.sh image   # 執行用映像 es-mcp:dev
```

airgap 環境請先設 `ES_MCP_OFFLINE=1`（使用已載入的 `es-mcp:deps`，建置時不連網）。

## 執行

```bash
openssl rand -hex 32 | sed 's/^/openwebui:/' > tokens   # 每個 client 一行 名稱:token

docker run --rm -p 8080:8080 \
  -v $PWD/tokens:/run/secrets/tokens:ro -e ES_MCP_CLIENT_TOKENS_FILE=/run/secrets/tokens \
  -v $PWD/es-api-key:/run/secrets/es-api-key:ro -e ES_API_KEY_FILE=/run/secrets/es-api-key \
  -v $PWD/ca.crt:/run/secrets/ca.crt:ro -e ES_CA_CERT=/run/secrets/ca.crt \
  -e ES_URL=https://es.example:9200 \
  es-mcp:dev
```

- `POST /mcp`：MCP（Bearer token）
- `GET /healthz`：健康檢查
- `GET /metrics`：Prometheus 指標（`es_mcp_tool_calls_total`、`es_mcp_guardrail_rejections_total`、`es_mcp_tool_duration_seconds`、`es_mcp_esql_cancelled_total`）

## 主要設定

| 環境變數 | 說明 |
| :--- | :--- |
| `ES_URL` | Elasticsearch 位址（必填）。必須是 `https://`，且不可在 URL 中帶帳密 |
| `ES_API_KEY_FILE` / `ES_API_KEY` | 唯讀 API key（必填其一）。正式環境只用 `_FILE`：環境變數會出現在 `docker inspect` 中 |
| `ES_CA_CERT` | ES 的 CA 憑證（選填，私有 CA 時必填） |
| `ES_MCP_ALLOW_INSECURE_HTTP` | 設為 `true` 時允許 `http://` 的 ES_URL（只限本機測試） |
| `ES_MCP_CLIENT_TOKENS_FILE` | client token 檔（必填） |
| `ES_MCP_ALLOWED_HOSTS` | 允許的 Host；K8s 要加上 Service 與 Ingress 網域 |
| `ES_MCP_LISTEN` | 監聽位址，預設 `0.0.0.0:8080` |
| `ES_MCP_CONFIG_DIR` | `protocols.yaml` 所在目錄，預設 `/etc/es-mcp` |
| `ES_REQUEST_TIMEOUT_SECS` | 單次 ES 請求逾時，預設 30 秒 |

協定、索引、查詢上限（`limits`）、ECS 對照（`ecs_aliases`），以及關聯工具用的 `summary_fields`、`top_fields`、`entity_fields` 都設定在 `config/protocols.yaml`。

## 工具

| 工具 | 說明 |
| :--- | :--- |
| `get_field_catalog` | 列出某協定索引的實際欄位與型別，並標示不同索引間型別不一致的欄位 |
| `inspect_field_values` | 某欄位的 Top-N 值、占比、不同值數與資料時間範圍。text 欄位會自動改用 `.keyword` 或直接統計；型別不一致時用 `TO_STRING` 合併 |
| `correlate_by_flow` | 用 `flow_id` 或 `community_id`（1～50 個）查同一連線在 5 個協定的事件，平行查詢後依時間合併成時間軸。每筆顯示的欄位由 `protocols.yaml` 的 `summary_fields` 決定 |
| `pivot_entity_summary` | 單一 ip（可 CIDR）、domain、email、sid 在 5 個協定的事件數、來源與目的數、首末次時間，以及 `top_fields` 的 Top 值。比對欄位由 `entity_fields` 決定；email 也比對 `<a@b>` 與多值欄位 |
| `run_guarded_esql` | 經護欄檢查的 ES\|QL，護欄內容見下方 |

`correlate_by_flow` 與 `pivot_entity_summary` 的查詢由程式產生：欄位先用 `_field_caps` 確認存在（不存在就略過、型別不一致就轉字串），使用者給的值一律以 ES|QL 參數（`?`）傳送，不會拼進查詢字串。時間範圍預設 24 小時、上限 7 天。

`run_guarded_esql` 的護欄：

- 索引白名單；`FROM` 之後的指令限白名單（不能用 FORK、ENRICH、LOOKUP、COMPLETION 等）。
- 攔截 ECS 欄位並提示對應的 EVE 欄位。
- 明細查詢必須有 KEEP；大欄位與 `_source` 只能用在 WHERE。
- 常見寫法錯誤直接拒絕並說明改法：單引號字串、WHERE 用 `=`、`CASE WHEN`、LIKE 用 `%`、`flow_id` 加引號、在 WHERE 比較時間欄位（時間請用參數）。
- 時間範圍：明細預設 1 小時、上限 24 小時；彙總（STATS）預設 24 小時、上限 7 天。
- 回傳上限：預設 100 列（最多 500）、30 欄、約 30,000 字元，超過會截斷並註明。
- 查詢逾時自動取消。
- ES 的錯誤與警告會附上修正提示。
- log 中的 Markdown 與 HTML 會被跳脫。

ES 唯讀 role 不需要任何 cluster 權限（`"cluster": []`），範例見 `../docs/real-env-adaptation.md` 第 7 節。

## K8s

```bash
kubectl -n soc create secret generic es-mcp-es-key --from-file=api-key=./es-api-key
kubectl -n soc create secret generic es-mcp-client-tokens --from-file=tokens=./tokens
# ECK 的 <cluster>-es-http-certs-public 需複製到同一 namespace
kubectl apply -k .     # 先修改 kustomization.yaml 與 k8s/ 中標示 CHANGE 的值
```

## Client 接入

| Client | 設定 |
| :--- | :--- |
| Open WebUI（≥ 0.6.31） | Admin Settings → External Tools → 新增，Type 選 `MCP (Streamable HTTP)`，URL `http://es-mcp.soc.svc:8080/mcp`，Auth 選 Bearer 填 token |
| opencode | `opencode.json`：`"mcp": {"es-mcp": {"type": "remote", "url": "https://…/mcp", "headers": {"Authorization": "Bearer {env:ES_MCP_TOKEN}"}, "oauth": false}}` |

Skills 的安裝見 `../soc-skills/README.md`。
