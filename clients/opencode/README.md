# opencode

opencode 1.19.6（已實測設定載入、`mcp list` 連線、skill 載入與權限規則解析）。2.x 的設定格式不同，不採用；npm 上的 `opencode2` 是佔位套件，不要安裝。

| 檔案 | 用途 |
| :--- | :--- |
| `opencode.local.json` | stdio：opencode 在本機執行 `docker run -i --rm es-mcp:dev` |
| `opencode.remote.json` | HTTP：連 K8s 的 es-mcp（經 Ingress） |
| `.opencode/agents/soc-analyst.md` | 唯讀分析 agent |

## 設定

1. 選一份範本複製為工作目錄的 `opencode.json`，一併複製 `.opencode/`。
2. Skill 與 pipeline：

   ```bash
   mkdir -p .opencode/skills && cp -r <repo>/skills/elastic-query-basics .opencode/skills/
   cp -r <repo>/pipelines .
   ```

3. 環境變數（不寫進設定檔或 git）：

   | 範本 | 變數 |
   | :--- | :--- |
   | local | `ES_MCP_SECRETS_DIR`（內含 `es-api-key`、`ca.crt`，見 `download.md`）、`ES_URL` |
   | remote | `ES_MCP_URL`（例如 `https://es-mcp.soc.example/mcp`）、`ES_MCP_TOKEN` |

   remote 用私有 CA 時加 `NODE_EXTRA_CA_CERTS=/path/to/ca.crt`。

4. 確認：

   ```bash
   opencode mcp list        # soc-es 為 connected；remote 回 401 表示 token 錯誤
   opencode debug skill     # 列出 elastic-query-basics
   opencode agent list      # 有 soc-analyst (primary)
   ```

5. 啟動後按 Tab 切到 `soc-analyst` 再提問。

## remote 的伺服器端

- token：每位工程師一組 `opencode-<使用者>:<token>`，寫進 `es-mcp-client-tokens` Secret；撤銷時刪掉該行並重啟 Pod。
  產生：`python3 -c 'import secrets;print(secrets.token_hex(24))'`。
- Ingress：參考 `es-mcp/k8s/ingress.example.yaml`（不在 kustomization 內），主機名稱加到 `ES_MCP_ALLOWED_HOSTS`。
- NetworkPolicy：`networkpolicy.yaml` 的 `ingress-nginx` 改成實際的 ingress controller namespace。

## 設定說明

- `{env:VAR}`：opencode 只展開這種寫法；未設定時變成空字串。
- `"oauth": false`：es-mcp 用 Bearer token，不關掉會嘗試 OAuth。
- `"timeout": 60000`：`pivot_entity_summary` 會平行執行多個查詢。
- MCP 工具名稱是 `soc-es_<工具名>`，權限規則用 `soc-es_*` 比對。

soc-analyst 的權限依序比對，最後符合的規則生效：

| 權限 | 設定 | 原因 |
| :--- | :--- | :--- |
| `*` | deny | 關閉 shell、編輯、寫檔、網路 |
| `read` | allow（`.env` 除外） | 讀 skill 與 pipeline |
| `skill` | 只開放 `elastic-query-basics` | |
| `soc-es_*` | allow | es-mcp 工具（全部唯讀） |
| `todowrite`、`question` | allow | 規劃步驟、向使用者確認 |

## 模型

透過 OpenAI 相容 API 連 vLLM v0.35.0，模型要支援 function calling：vLLM 加 `--enable-auto-tool-choice` 與對應的 `--tool-call-parser`。

## 隔離

opencode 能執行 shell，又會讀到攻擊者可控的 log 字串：分析一律用 soc-analyst；開發時在容器內執行，網路只開放 es-mcp 與 LLM endpoint；client 端只持有 es-mcp 的 token 或唯讀 API key，不持有 Kibana 憑證。
