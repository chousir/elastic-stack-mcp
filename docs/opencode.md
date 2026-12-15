# opencode 串接 es-mcp

使用 opencode **1.19.6**（V1）。以下設定都已用 1.19.6 實測過：
- 設定可以載入。
- `opencode mcp list` 顯示 connected；token 錯誤時會回 401。
- 4 個 soc-* skill 都能載入。
- agent 的權限規則解析正確。

opencode 2.x（V2）的設定格式不同，實測時 `mcp list` 讀不到 MCP 伺服器，所以不採用。
npm 上的 `opencode2` 是佔位套件（`0.0.1-security`），不要安裝。

| 檔案 | 用途 |
| :--- | :--- |
| `clients/opencode/opencode.json` | MCP 連線設定 |
| `clients/opencode/.opencode/agents/soc-analyst.md` | 唯讀分析 agent（shell、編輯、寫檔皆關閉） |

## 1. 伺服器端

1. **發 token**：每位工程師一組，名稱用 `opencode-<使用者>`，寫進 `es-mcp-client-tokens` Secret 的 `tokens`。
   格式是每行 `名稱:token`，token 至少 32 字元。產生 token：`python3 -c 'import secrets;print(secrets.token_hex(24))'`。
   要撤銷某人時，刪掉那一行並重啟 Pod。
2. **Ingress 與 TLS**：opencode 在叢集外，要經過 Ingress 連線。參考 `es-mcp/k8s/ingress.example.yaml`，
   這個檔案不在 kustomization 裡，要調整 `CHANGE` 的值後自行套用。
3. **Host 白名單**：把 Ingress 的主機名稱加到 `deployment.yaml` 的 `ES_MCP_ALLOWED_HOSTS`，沒加會被拒絕（403）。
4. **NetworkPolicy**：`networkpolicy.yaml` 中的 `ingress-nginx` 要改成實際的 ingress controller namespace。

## 2. 用戶端

1. 取得 opencode：載入 `packages/images/opencode.tar.gz`（見 `download.md`），或解開 `packages/bin/opencode-linux-x64.tar.gz`。
2. 把 `clients/opencode/` 的 `opencode.json` 和 `.opencode/` 複製到工作目錄，`url` 改成 Ingress 的網址。
3. 把 `soc-skills/soc-*` 複製到 `.opencode/skills/`。
4. 設定 token 環境變數，不要寫進設定檔或 git：`export ES_MCP_TOKEN=<token>`。
5. 如果憑證由私有 CA 簽發，用 `NODE_EXTRA_CA_CERTS=/path/to/ca.crt` 指定 CA。
6. 確認：
   ```bash
   opencode mcp list        # soc-es 應為 connected；401 表示 token 錯誤
   opencode debug skill     # 應列出 4 個 soc-* skill
   opencode agent list      # 應有 soc-analyst (primary)
   ```
   用容器執行時：
   ```bash
   docker run -it --rm -v "$PWD:/work" -w /work -e ES_MCP_TOKEN ghcr.io/anomalyco/opencode:1.19.6 mcp list
   ```
7. 啟動 opencode 後，按 Tab 切到 `soc-analyst` agent 再提問。

## 3. 設定說明

- `"oauth": false`：es-mcp 用 Bearer token；沒有關掉的話，opencode 會嘗試走 OAuth。
- `{env:ES_MCP_TOKEN}`：opencode 只展開這種寫法，`$VAR` 不會展開。變數沒設定時會變成空字串，連線會回 401。
- `"timeout": 60000`：`pivot_entity_summary` 會平行執行多個查詢，所以逾時設為 60 秒。
- `"share": "disabled"`、`"autoupdate": false`：不分享 session，也不自動更新。
- MCP 工具在 opencode 裡的名稱是 `soc-es_<工具名>`，權限規則用 `soc-es_*` 比對。

soc-analyst 的權限規則依序比對，**最後一條符合的規則生效**：

| 權限 | 設定 | 原因 |
| :--- | :--- | :--- |
| `*` | deny | 預設全部關閉（shell、編輯、寫檔、網路） |
| `read` | allow（`.env` 除外） | 讀 skill 的 references |
| `skill` | 只開放 `soc-*` | 只載入本案的 skills |
| `soc-es_*` | allow | es-mcp 工具（全部唯讀） |
| `todowrite`、`question` | allow | 規劃步驟、向使用者確認 |

> 目前沒有模型可用，所以「`soc-es_*` 規則確實套用在 MCP 工具上」這點還沒驗證過。接上模型後，
> 在 soc-analyst 對 `soc-es_get_field_catalog` 設 deny，確認模型呼叫時會被拒絕。

## 4. 模型

opencode 透過 OpenAI 相容 API 連到內部的 vLLM。模型必須支援原生 function calling：
vLLM 要加 `--enable-auto-tool-choice`，並設定正確的 `--tool-call-parser`。換模型前先跑一次 `eval/mini-eval.yaml`。

## 5. 隔離

opencode 能執行 shell，又會讀到攻擊者可以控制的 log 字串，所以：

- 分析一律用 soc-analyst agent。
- 開發（改 skill、測試）時在容器中執行，網路只開放 es-mcp 和 LLM endpoint。
- 用戶端只持有 es-mcp 的 token，不持有 Elasticsearch 或 Kibana 的憑證。
