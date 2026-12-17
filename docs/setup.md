# 建立流程

從載入映像到第一次分析。人可以逐步照做；已連上模型的 opencode（用預設的 build agent，data-analyst 沒有 shell 權限）或 Hermes 可代做標示為「agent」的步驟。

agent 不能代做：

- 需要主機 Docker 或 kubectl 的步驟：client 在容器內，沒有 Docker。
- 需要 Kibana 管理員的步驟：由人執行，或由人臨時提供帳密給 agent。帳密不得寫入檔案或設定。

所有指令可重複執行。

## 要填的值

存成 `~/.config/es-mcp/setup.env`（權限 0600），後面的指令只引用這些變數：

```bash
ES_URL=https://<es-host>:9200
KIBANA_URL=https://<kibana-host>:5601
ES_CA=                                             # 要驗證 ES 憑證時填 ca.crt 的絕對路徑；留空不驗證
VLLM_BASE_URL=http://<vllm-host>:8000/v1
VLLM_MODEL=qwen4
VLLM_API_KEY=                                      # vLLM 沒有設 --api-key 時留空
PACKAGES=/home/<user>/packages                     # 解開的 airgap 套件
REPO=/home/<user>/elastic-stack-mcp
ES_MCP_SECRETS_DIR=/home/<user>/.config/es-mcp     # es-api-key、tokens、ca.crt
ES_MCP_DATASETS=/home/<user>/.config/es-mcp/datasets.yaml
PIPELINE_DIR=/home/<user>/elastic-stack-mcp/examples/suricata/skills  # 自己的 pipeline Skill 目錄
OPENCODE_DIR=/home/<user>/opencode                 # opencode 的工作目錄，容器內是 /work
HERMES_DIR=/home/<user>/.hermes                    # 容器內是 /opt/data
HERMES_UID=1000                                    # id -u
HERMES_GID=1000                                    # id -g
```

本文以 `examples/suricata` 為例。換成其他資料時，先決定要查的索引，B1 與 B2 的 `names` 改成這些索引，並在 B4 寫進 `datasets.yaml`；三處必須相同。

`ES_CA` 的兩種做法：

| | 填 CA 路徑 | 留空 |
| :--- | :--- | :--- |
| ES 憑證 | 用該 CA 驗證，不符就拒絕連線 | 不驗證，es-mcp 啟動時在 stderr 警告 |
| 取得方式 | ECK Secret `<cluster>-es-http-certs-public` 的 `ca.crt`，放在 `$ES_MCP_SECRETS_DIR/ca.crt` | — |

每次開新的 shell（bash）先執行：

```bash
set -a; . ~/.config/es-mcp/setup.env; set +a
token() { sed -n "s/^$1://p" "$ES_MCP_SECRETS_DIR/tokens"; }
verify() { "$REPO/scripts/verify-offline.sh" "$@"; }
compose() {
  OPENCODE_ES_MCP_TOKEN=$(token opencode) docker compose -f "$REPO/es-mcp/docker/compose.yaml" \
    ${ES_CA:+-f "$REPO/es-mcp/docker/compose.ca.yaml"} "$@"
}
```

## A. 匯入

### A1. 檢查並解開套件

- **執行位置**：Docker 主機，放置 tar 的目錄
- **可由誰執行**：人
- **需要的權限**：讀寫該目錄
- **指令**：

  ```bash
  sha256sum -c elastic-stack-mcp-airgap-*.tar.sha256
  tar -xf elastic-stack-mcp-airgap-*.tar -C "$(dirname "$PACKAGES")"
  ```

- **預期結果**：`OK`，`$PACKAGES` 下有 `images/`、`repo/`、`skills/`
- **驗證**：`ls "$PACKAGES/MANIFEST" "$PACKAGES/SHA256SUMS"`
- **失敗時**：校驗碼不符表示搬運時損毀，重新複製 tar

### A2. 載入映像並取回 repo

- **執行位置**：Docker 主機
- **可由誰執行**：人
- **需要的權限**：可執行 docker
- **指令**：

  ```bash
  for f in "$PACKAGES"/images/*.tar.gz; do docker load < "$f"; done
  [ -d "$REPO/.git" ] || git clone "$PACKAGES/repo/elastic-stack-mcp.bundle" "$REPO"
  ```

- **預期結果**：每個映像顯示 `Loaded image`；`$REPO` 有 `es-mcp/`、`skills/`、`clients/`
- **驗證**：`verify --steps 1-2 --packages "$PACKAGES"`
- **失敗時**：訊息會指出未載入的映像，對該檔重新 `docker load`

### A3. 把 repo 放進 client 的目錄

- **執行位置**：Docker 主機
- **可由誰執行**：人
- **需要的權限**：讀寫 `$OPENCODE_DIR`、`$HERMES_DIR`
- **指令**：

  ```bash
  install -d -m 0700 "$OPENCODE_DIR" "$HERMES_DIR"
  for d in "$OPENCODE_DIR" "$HERMES_DIR"; do
    [ -d "$d/elastic-stack-mcp/.git" ] || git clone "$REPO" "$d/elastic-stack-mcp"
  done
  ```

- **預期結果**：容器內的 agent 能在 `/work/elastic-stack-mcp`（opencode）、`/opt/data/elastic-stack-mcp`（Hermes）讀到 repo
- **驗證**：`ls "$OPENCODE_DIR/elastic-stack-mcp/docs/setup.md" "$HERMES_DIR/elastic-stack-mcp/docs/setup.md"`
- **失敗時**：只用其中一個 client 時，只建立該目錄

## B. 唯讀 API key

es-mcp 只接受 API key，不支援帳號密碼。

### B1. 建立 role 與 user

- **執行位置**：Kibana（`$KIBANA_URL`）→ Dev Tools
- **可由誰執行**：人；或由人臨時提供管理員帳密，agent 對 `$ES_URL` 呼叫相同的 API
- **需要的權限**：Kibana 管理員（`manage_security`）
- **指令**：

  ```console
  PUT _security/role/es-mcp-reader
  {
    "cluster": ["manage_own_api_key"],
    "indices": [{
      "names": ["alert-rollover-*", "http-rollover-*", "mail-rollover-*", "sip-rollover-*", "ike-rollover-*"],
      "privileges": ["read", "view_index_metadata"]
    }],
    "applications": [{ "application": "kibana-.kibana", "privileges": ["feature_dev_tools.read"], "resources": ["*"] }]
  }

  POST _security/user/es-mcp-reader
  {
    "password": "<es-mcp-reader 的密碼>",
    "roles": ["es-mcp-reader"]
  }
  ```

  也可在 Stack Management → Roles／Users 建立相同內容：cluster 權限 `manage_own_api_key`、上述索引的 `read` 與 `view_index_metadata`、Kibana 的 Dev Tools `Read`。

- **預期結果**：`created` 為 `true`；重複執行時為 `false`（更新，密碼改成這次的值）
- **驗證**：以 `es-mcp-reader` 登入 Kibana，看得到 Stack Management → API keys
- **失敗時**：登入後 403 表示 role 缺少 Kibana 的 Dev Tools 權限；API keys 頁面不可用表示缺少 `manage_own_api_key`

`manage_own_api_key` 與 Dev Tools 只供這個 user 建立 key；B2 的 `role_descriptors` 讓 key 不帶任何 cluster 權限。

### B2. 以該 user 建立 API key

- **執行位置**：Kibana，以 `es-mcp-reader` 登入
- **可由誰執行**：人；或由人臨時提供 `es-mcp-reader` 的密碼，agent 對 `$ES_URL` 呼叫相同的 API
- **需要的權限**：`es-mcp-reader`
- **指令**：先查詢，已有 `es-mcp-read` 且 `es-api-key` 已存檔時略過建立。

  ```console
  GET _security/api_key?name=es-mcp-read&owner=true&active_only=true

  POST _security/api_key
  {
    "name": "es-mcp-read",
    "role_descriptors": {
      "es-mcp-read": {
        "cluster": [],
        "indices": [{
          "names": ["alert-rollover-*", "http-rollover-*", "mail-rollover-*", "sip-rollover-*", "ike-rollover-*"],
          "privileges": ["read", "view_index_metadata"]
        }]
      }
    }
  }
  ```

  也可用 Stack Management → API keys → Create API key：不設期限，開啟 Control security privileges 並貼上 `role_descriptors` 的內容，格式選 Encoded。

- **預期結果**：回應有 `encoded`，沒有 `expiration`
- **驗證**：再執行一次上面的 `GET`，列出 `es-mcp-read` 且 `invalidated` 為 `false`
- **失敗時**：403 表示不是以 `es-mcp-reader` 登入，或 B1 的 role 缺少 `manage_own_api_key`

`encoded` 只顯示這一次；遺失時刪除該 key 再重建。

### B3. 存放 secrets

- **執行位置**：Docker 主機
- **可由誰執行**：人
- **需要的權限**：讀寫 `$ES_MCP_SECRETS_DIR`
- **指令**：貼上 B2 的 `encoded` 後按 Enter。es-mcp 以 uid 65532 讀取檔案，靠目錄權限保護。

  ```bash
  install -d -m 0700 "$ES_MCP_SECRETS_DIR"
  [ -s "$ES_MCP_SECRETS_DIR/es-api-key" ] || { read -rsp 'encoded: ' k; printf '%s' "$k" > "$ES_MCP_SECRETS_DIR/es-api-key"; unset k; }
  touch "$ES_MCP_SECRETS_DIR/tokens"
  for name in opencode hermes openwebui; do
    grep -q "^$name:" "$ES_MCP_SECRETS_DIR/tokens" ||
      printf '%s:%s\n' "$name" "$(python3 -c 'import secrets; print(secrets.token_hex(24))')" >> "$ES_MCP_SECRETS_DIR/tokens"
  done
  chmod 0644 "$ES_MCP_SECRETS_DIR/es-api-key" "$ES_MCP_SECRETS_DIR/tokens"
  ```

- **預期結果**：`es-api-key` 有內容；`tokens` 有 3 行 `名稱:token`
- **驗證**：`verify --steps 3 --es-url "$ES_URL" --api-key-file "$ES_MCP_SECRETS_DIR/es-api-key" ${ES_CA:+--ca "$ES_CA"}`
- **失敗時**：看訊息中的連線或認證錯誤；401 表示 `es-api-key` 內容不對，刪除該檔後重做

### B4. 放置 datasets.yaml

- **執行位置**：Docker 主機
- **可由誰執行**：人
- **需要的權限**：讀寫 `$ES_MCP_DATASETS` 所在目錄
- **指令**：使用範例時直接複製；其他資料依 [real-env-adaptation.md](real-env-adaptation.md) 建立。

  ```bash
  [ -e "$ES_MCP_DATASETS" ] || install -m 0644 "$REPO/examples/suricata/datasets.yaml" "$ES_MCP_DATASETS"
  ```

- **預期結果**：`$ES_MCP_DATASETS` 存在，權限 0644
- **驗證**：`verify --steps 4-5 --datasets "$ES_MCP_DATASETS" --es-url "$ES_URL" --api-key-file "$ES_MCP_SECRETS_DIR/es-api-key" ${ES_CA:+--ca "$ES_CA"}`
- **失敗時**：設定錯誤會寫明行號；第 4 步列出多出或缺少的權限（回 B2 重建）或不符的資料集；第 5 步看附上的 es-mcp log

## C. 啟動 es-mcp（HTTP）

沒有 K8s 用 C1，有 K8s 用 C2。

### C1. 單機 Docker

- **執行位置**：Docker 主機
- **可由誰執行**：人
- **需要的權限**：可執行 docker
- **指令**：

  ```bash
  compose up -d --force-recreate es-mcp
  ```

- **預期結果**：`es-mcp-es-mcp-1` 為 Started，只聽 `127.0.0.1:8080`
- **驗證**：`verify --steps 6 --mcp-url http://127.0.0.1:8080 --mcp-token-file <(token opencode)`
- **失敗時**：`compose logs es-mcp`；`address already in use` 時以 `ES_MCP_PORT` 換 port

### C2. K8s

- **執行位置**：有 kubectl 的主機，`$REPO`
- **可由誰執行**：人
- **需要的權限**：可在目標 namespace 建立 Secret、Deployment、NetworkPolicy
- **指令**：先把映像推到內部 registry，並修改 `kustomization.yaml` 與 `k8s/` 中標示 `CHANGE` 的值。

  ```bash
  install -D -m 0644 "$ES_MCP_DATASETS" "$REPO"/es-mcp/config/datasets.yaml
  docker tag es-mcp:dev registry.internal/soc/es-mcp:0.1.0 && docker push registry.internal/soc/es-mcp:0.1.0
  kubectl -n soc create secret generic es-mcp-es-key --from-file=api-key="$ES_MCP_SECRETS_DIR/es-api-key" --dry-run=client -o yaml | kubectl apply -f -
  kubectl -n soc create secret generic es-mcp-client-tokens --from-file=tokens="$ES_MCP_SECRETS_DIR/tokens" --dry-run=client -o yaml | kubectl apply -f -
  kubectl apply -k "$REPO/es-mcp"
  kubectl -n soc rollout restart deploy/es-mcp
  ```

  要驗證 ES 憑證時，把 ECK 的 `<cluster>-es-http-certs-public` 複製到同一 namespace，並取消 `es-mcp/k8s/deployment.yaml` 中 `ES_CA_CERT` 的註解。
  K8s 外的 client 經 Ingress 連線：套用修改過的 `es-mcp/k8s/ingress.example.yaml`，主機名稱加到 `ES_MCP_ALLOWED_HOSTS`，`es-mcp/k8s/networkpolicy.yaml` 的 `ingress-nginx` 改成實際的 namespace。

- **預期結果**：2 個 Pod 為 Ready
- **驗證**：`kubectl -n soc rollout status deploy/es-mcp && kubectl -n soc logs deploy/es-mcp | head -3`（啟動訊息含 datasets）；有 Ingress 時加 `verify --steps 6 --mcp-url https://<es-mcp-host> --mcp-token-file <(token opencode) --mcp-ca <CA>`
- **失敗時**：401 是 token 錯誤；403 是 Host 不在 `ES_MCP_ALLOWED_HOSTS`；連不上 ES 時檢查 `es-mcp/k8s/networkpolicy.yaml`

## D. 模型

### D1. 確認 vLLM

- **執行位置**：Docker 主機
- **可由誰執行**：人
- **需要的權限**：可連線到 `$VLLM_BASE_URL`
- **指令**：vLLM 由環境自備，啟動參數見 [clients/vllm/README.md](../clients/vllm/README.md)。有 API key 時先存檔：

  ```bash
  [ -z "$VLLM_API_KEY" ] || (umask 077; printf '%s' "$VLLM_API_KEY" > "$ES_MCP_SECRETS_DIR/vllm-key")
  ```

- **預期結果**：模型以 `tool_calls` 呼叫 es-mcp 工具，不是把呼叫寫成文字
- **驗證**：

  ```bash
  verify --steps 7 --datasets "$ES_MCP_DATASETS" --es-url "$ES_URL" --api-key-file "$ES_MCP_SECRETS_DIR/es-api-key" ${ES_CA:+--ca "$ES_CA"} \
    --llm-url "$VLLM_BASE_URL" --llm-model "$VLLM_MODEL" ${VLLM_API_KEY:+--llm-key-file "$ES_MCP_SECRETS_DIR/vllm-key"}
  ```

- **失敗時**：訊息會指出要檢查的 vLLM 參數（`--served-model-name`、`--max-model-len`、`--tool-call-parser`）

## E. client

只做要用的 client。

### E1. opencode

- **執行位置**：Docker 主機；或 opencode 容器內，先設 `REPO=/work/elastic-stack-mcp OPENCODE_DIR=/work PIPELINE_DIR=/work/elastic-stack-mcp/examples/suricata/skills`
- **可由誰執行**：人；agent（build agent）
- **需要的權限**：讀寫 `$OPENCODE_DIR`
- **指令**：

  ```bash
  mkdir -p "$OPENCODE_DIR/.opencode/skills" "$OPENCODE_DIR/.opencode/agents"
  [ -e "$OPENCODE_DIR/opencode.json" ] || cp "$REPO/clients/opencode/opencode.remote.json" "$OPENCODE_DIR/opencode.json"
  cp "$REPO/clients/opencode/.opencode/agents/data-analyst.md" "$OPENCODE_DIR/.opencode/agents/"
  cp -r "$REPO"/skills/*/ "$PIPELINE_DIR"/*/ "$OPENCODE_DIR/.opencode/skills/"
  ```

  已有 `opencode.json` 時，把範本的 `provider`、`model`、`mcp` 合併進去。

- **預期結果**：`opencode.json`、`data-analyst` agent 與所有 Skill 就位
- **驗證**：主機執行 `compose run --rm opencode mcp list` 與 `compose run --rm opencode debug skill`；容器內執行 `opencode mcp list` 與 `opencode debug skill`。`es` 為 connected，並列出 `elastic-query-basics` 與 `pipeline-ip-cross-protocol`
- **失敗時**：401 表示 token 不符，重做 C1；連不上時看 `compose logs es-mcp`

### E2. Hermes

- **執行位置**：Docker 主機；或 Hermes 容器內，先設 `REPO=/opt/data/elastic-stack-mcp HERMES_DIR=/opt/data PIPELINE_DIR=/opt/data/elastic-stack-mcp/examples/suricata/skills`，並由人提供 hermes 的 token
- **可由誰執行**：人；agent
- **需要的權限**：讀寫 `$HERMES_DIR`
- **指令**：

  ```bash
  mkdir -p "$HERMES_DIR/skills"
  cp -r "$REPO"/skills/*/ "$PIPELINE_DIR"/*/ "$HERMES_DIR/skills/"
  [ -e "$HERMES_DIR/config.yaml" ] || cp "$REPO/clients/hermes/config.http.yaml" "$HERMES_DIR/config.yaml"
  touch "$HERMES_DIR/.env" && chmod 0600 "$HERMES_DIR/.env"
  add() { grep -q "^$1=" "$HERMES_DIR/.env" || printf '%s=%s\n' "$1" "$2" >> "$HERMES_DIR/.env"; }
  add VLLM_BASE_URL "$VLLM_BASE_URL"
  add VLLM_API_KEY "${VLLM_API_KEY:-none}"
  add ES_MCP_URL http://es-mcp:8080/mcp
  add ES_MCP_TOKEN "$(token hermes)"
  ```

  已有 `config.yaml` 時，把範本的 `model` 與 `mcp_servers` 合併進去。es-mcp 在 K8s 時，`ES_MCP_URL` 用 `http://es-mcp.soc.svc:8080/mcp`。

- **預期結果**：`$HERMES_DIR` 有 `config.yaml`、`.env` 與所有 Skill
- **驗證**：主機執行 `compose up -d --force-recreate hermes`，再執行 `compose exec -u hermes hermes hermes mcp test es` 與 `compose exec -u hermes hermes hermes skills list`；容器內直接執行 `hermes mcp test es` 與 `hermes skills list`
- **失敗時**：`unsafe_control_permissions` 表示 `$HERMES_DIR` 可被其他使用者寫入，執行 `chmod go-w "$HERMES_DIR"`；401 時比對 `.env` 的 `ES_MCP_TOKEN` 與 `tokens`

### E3. Open WebUI

- **執行位置**：Docker 主機啟動，其餘在 Open WebUI 網頁（`http://127.0.0.1:3000`）
- **可由誰執行**：人
- **需要的權限**：Open WebUI 管理員
- **指令**：

  ```bash
  compose up -d open-webui
  token openwebui
  ```

  接著依 [clients/open-webui/README.md](../clients/open-webui/README.md) 設定模型、External Tools 與 Skill。

- **預期結果**：網頁可登入，External Tools 有 es-mcp 的 6 個工具（`datasets.yaml` 沒有 `keys` 時為 4 個）
- **驗證**：在 External Tools 按連線測試；Workspace → Skills 有 `elastic-query-basics` 與 `pipeline-ip-cross-protocol`
- **失敗時**：403 表示 URL 的 host 不在 `ES_MCP_ALLOWED_HOSTS`；401 表示 token 錯誤

## F. 第一次分析

### F1. 執行 pipeline

- **執行位置**：client
- **可由誰執行**：人
- **需要的權限**：無
- **指令**：把 IP 換成環境中有活動的位址。opencode 用 `compose run --rm opencode` 啟動後，按 Tab 切到 `data-analyst`；Hermes 用 `compose exec -u hermes hermes hermes`。

  ```text
  用 pipeline-ip-cross-protocol 分析 203.0.113.10 過去 24 小時的活動
  ```

- **預期結果**：依序呼叫 `summarize_by_key`、`run_guarded_esql`、`correlate_by_key`，輸出時間軸與判讀
- **驗證**：`compose logs es-mcp | grep '"target":"audit"'` 有該 client 的工具呼叫
- **失敗時**：沒有工具呼叫時重做 D1；查無事件時依 [real-env-adaptation.md](real-env-adaptation.md) 檢查時間欄位與索引
