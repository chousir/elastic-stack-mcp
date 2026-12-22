# 部署

四步：匯入 → 在 Kibana 建立唯讀使用者 → 修改設定 → 執行 playbook。第一次使用建議先照 [quickstart.md](quickstart.md) 用範例走一遍。所有指令與 playbook 都可重複執行。

部署主機需要：Debian 13 amd64、Docker 與 Compose、ansible-core（Debian 套件 `ansible-core`）、python3、curl、git；部署到 K8s 時另需 kubectl。執行的使用者要能使用 docker，不需要 sudo。

部署到哪裡：

| playbook | es-mcp | Open WebUI | opencode、Hermes |
| :--- | :--- | :--- | :--- |
| `deploy-docker.yml` | 本機 Docker | 本機 Docker | 本機 Docker |
| `deploy-k8s.yml` | K8s | K8s | 本機 Docker（選用） |

## 1. 匯入

### 1.1 檢查並解開套件

- **執行位置**：部署主機，放 tar 的目錄
- **指令**：

  ```bash
  sha256sum -c elastic-stack-mcp-airgap-*.tar.sha256
  tar -xf elastic-stack-mcp-airgap-*.tar -C ~
  ```

- **預期結果**：顯示 `OK`；`~/packages` 下有 `images/`、`repo/`、`MANIFEST`
- **失敗時**：校驗碼不符表示搬運時損毀，重新複製 tar

### 1.2 載入映像，取回 repo

- **執行位置**：部署主機
- **指令**：

  ```bash
  for f in ~/packages/images/*.tar.gz; do docker load < "$f"; done
  [ -d ~/elastic-stack-mcp ] || git clone ~/packages/repo/elastic-stack-mcp.bundle ~/elastic-stack-mcp
  ~/elastic-stack-mcp/scripts/verify-offline.sh --steps 1-2 --packages ~/packages
  ```

- **預期結果**：最後一行是 `通過：第 1,2 步`
- **失敗時**：訊息會指出損毀的檔案或未載入的映像，對該檔重新執行 `docker load`

### 1.3 推送映像到內部 registry（只有 K8s 需要）

- **執行位置**：部署主機
- **指令**：`registry.internal` 換成你的 registry

  ```bash
  docker tag es-mcp:dev registry.internal/es-mcp:dev
  docker push registry.internal/es-mcp:dev
  docker tag ghcr.io/open-webui/open-webui:v0.14.0 registry.internal/open-webui:v0.14.0
  docker push registry.internal/open-webui:v0.14.0
  ```

- **預期結果**：兩個映像都顯示 `digest: sha256:…`
- **失敗時**：`unauthorized` 時先執行 `docker login registry.internal`

## 2. Kibana 的唯讀使用者

### 2.1 建立 role 與 user

- **執行位置**：Kibana → Dev Tools，以管理員登入
- **指令**：`names` 要和 `datasets.yaml` 的 `index` 完全相同，以下是 `examples/suricata` 的索引。密碼自訂，填進第 3 步的 `es_password`。

  ```console
  PUT _security/role/es-mcp-reader
  {
    "cluster": [],
    "indices": [{
      "names": ["alert-rollover-*", "http-rollover-*", "mail-rollover-*", "sip-rollover-*", "ike-rollover-*"],
      "privileges": ["read", "view_index_metadata"]
    }]
  }

  PUT _security/user/es-mcp-reader
  {
    "password": "<自訂密碼>",
    "roles": ["es-mcp-reader"]
  }
  ```

  也可以用畫面操作：Stack Management → Roles → Create role，名稱 `es-mcp-reader`，Index privileges 填上述索引與 `read`、`view_index_metadata`，其他都不填；再到 Users → Create user，指派這個 role。

- **預期結果**：`"created": true`；重複執行時為 `false`（已更新）
- **失敗時**：403 表示登入的帳號不是管理員

索引很多時，先在第 3 步填好 `datasets_file`，再由 playbook 產生 role 的內容：

```bash
cd ~/elastic-stack-mcp/ansible
ansible-playbook deploy-docker.yml --tags es-role
cat ~/elastic-mcp/es-role.txt
```

## 3. 修改設定

### 3.1 準備 datasets.yaml 與 Skill

- **執行位置**：部署主機
- **指令**：以 `examples/suricata` 為例；已經有自己的檔案時略過。其他資料依 [real-env-adaptation.md](real-env-adaptation.md) 建立：產生草稿後，可以用本地 LLM 補欄位說明與找關聯鍵（該文件第 2 節）。

  ```bash
  mkdir -p ~/elastic-mcp-config/skills
  cp -n ~/elastic-stack-mcp/examples/suricata/datasets.yaml ~/elastic-mcp-config/
  cp -rn ~/elastic-stack-mcp/skills/elastic-query-basics ~/elastic-stack-mcp/examples/suricata/skills/* ~/elastic-mcp-config/skills/
  ```

- **預期結果**：`~/elastic-mcp-config` 有 `datasets.yaml`，`skills` 中有 `elastic-query-basics`、`pipeline-ip-cross-protocol`、`pipeline-security-sweep` 與 `pipeline-ip-topology`。這些檔案由你維護，playbook 只讀取
- **失敗時**：找不到來源時，確認第 1.2 步的 repo 在 `~/elastic-stack-mcp`

### 3.2 填寫變數

- **執行位置**：部署主機，`~/elastic-stack-mcp/ansible`
- **指令**：

  ```bash
  cd ~/elastic-stack-mcp/ansible
  [ -e group_vars/all/secrets.yml ] || install -m 0600 group_vars/all/secrets.example.yml group_vars/all/secrets.yml
  ```

  用編輯器修改兩個檔案，每個變數都有說明：

  | 檔案 | 一定要填 |
  | :--- | :--- |
  | `group_vars/all/main.yml` | `datasets_file`、`skills_dir`（第 3.1 步的絕對路徑）、`es_url`、`vllm_base_url`、`vllm_model` |
  | `group_vars/all/main.yml`，部署到 K8s 時 | `k8s_es_mcp_image`、`k8s_webui_image`、`k8s_namespace`；本機要用 opencode 或 Hermes 時再填 `k8s_es_mcp_service_type`、`k8s_es_mcp_allowed_cidrs`、`k8s_es_mcp_url`，不用時把 `hermes_enabled`、`opencode_enabled` 改成 `false` |
  | `group_vars/all/secrets.yml` | `es_password`、`webui_admin_password` |

  常用的選項：

  | 變數 | 用途 |
  | :--- | :--- |
  | `es_ca_file` | 填 CA 檔路徑就驗證 ES 憑證，留空不驗證。ECK 的 CA 在 Secret `<cluster>-es-http-certs-public` 的 `ca.crt` |
  | `es_api_key`（`secrets.yml`） | 用唯讀 API key 取代密碼：填入 encoded 值，`es_password` 與 `es_username` 留空 |
  | `es_mcp_auth_token` | `true` 時每個 client 用自己的 token 連 es-mcp，稽核 log 分得出是誰 |
  | `webui_enabled`、`hermes_enabled`、`opencode_enabled` | 不需要的 client 改成 `false` |

- **預期結果**：`secrets.yml` 權限是 0600，且不會被 git 追蹤
- **失敗時**：填錯或漏填時，第 4 步一開始就會停止，並列出所有要修正的變數

## 4. 部署

### 4.1 執行 playbook

- **執行位置**：部署主機，`~/elastic-stack-mcp/ansible`
- **指令**：

  ```bash
  cd ~/elastic-stack-mcp/ansible
  ansible-playbook deploy-docker.yml
  ```

  部署到 K8s 時改用 `ansible-playbook deploy-k8s.yml`。`secrets.yml` 有用 ansible-vault 加密時加 `--ask-vault-pass`。

- **預期結果**：最後的 `failed=0`，「驗證結果」列出每一步的 `ok`，結尾是 `通過`。第一次啟動 Open WebUI 需要幾分鐘
- **失敗時**：依訊息修正後重跑，見下表

### 驗證失敗時

| 訊息開頭 | 檢查 |
| :--- | :--- |
| `datasets.yaml 無效` | 依訊息中的行號修正 |
| `FAIL [3]` | 401：密碼或 API key 錯誤。憑證錯誤：`es_ca_file` 不是簽發 ES 憑證的 CA。連不上：位址、DNS、防火牆 |
| `FAIL [4]` | 「缺少」或「多了」權限：修改第 2 步的 role。找不到索引、沒有資料、`time_field` 錯誤：修改 `datasets.yaml`。ES 連線失敗而第 3 步通過：容器解析不到主機名稱，設定 `docker_extra_hosts` |
| `FAIL [6]` | 在 `~/elastic-mcp` 執行 `docker compose logs es-mcp`；K8s 用 `kubectl -n elastic-mcp logs -l app.kubernetes.io/name=es-mcp` |
| `FAIL [7]` | 訊息會指出要檢查的 vLLM 參數，見 [clients/vllm](../clients/vllm/README.md) |
| `FAIL [8]` | 訊息會指出是哪個 client，以及它的輸出。K8s 時確認本機 IP 在 `k8s_es_mcp_allowed_cidrs` 內，`k8s_es_mcp_url` 指向有執行 es-mcp Pod 的節點 |

## 日常使用

docker 指令都在部署目錄執行（`deploy_dir`，預設 `~/elastic-mcp`）：

```bash
cd ~/elastic-mcp
```

| 工作 | 指令 |
| :--- | :--- |
| 啟動 | `docker compose up -d` |
| 停止（保留資料） | `docker compose down` |
| 狀態與 log | `docker compose ps`、`docker compose logs -f es-mcp` |
| 誰查了什麼 | `cat es-mcp/audit/audit-$(date -u +%F).jsonl`：每天一檔（UTC 日期），保留 `es_mcp_audit_keep_days` 天。K8s：`kubectl -n elastic-mcp logs -l app.kubernetes.io/name=es-mcp \| grep '"target":"audit"'` |

### opencode

```bash
docker compose run --rm opencode
```

按 Tab 切到 `data-analyst` 後輸入問題，例如：

```text
用 pipeline-ip-cross-protocol 分析 203.0.113.10 過去 24 小時的活動
用 pipeline-ip-topology 從 203.0.113.10 展開 2 層通聯
```

`opencode.json` 由 playbook 產生；個人設定放在 `~/elastic-mcp/opencode/home/.config/opencode/`。

### Hermes

```bash
docker compose exec hermes hermes
```

排程，每天 9 點巡檢前 24 小時：

```bash
docker compose exec hermes hermes cron create --deliver local --skill pipeline-security-sweep "0 9 * * *" "巡檢過去 24 小時，內部網域 corp.example"
docker compose exec hermes hermes cron list
```

每次執行的報告存成 Markdown：`~/elastic-mcp/hermes/data/cron/output/<排程 ID>/<日期_時間>.md`，內容是排程的提示與完整回覆。每個排程保留最新的 `hermes_report_keep` 份，檔案只有執行 playbook 的使用者能讀。

```bash
ls -t ~/elastic-mcp/hermes/data/cron/output/*/*.md | head
```

Hermes 的設定是 `~/elastic-mcp/hermes/data/config.yaml`，可以自行修改。只有 `main.yml` 中相關的變數改變時，playbook 才會換成新的設定，舊檔備份在同一目錄。

### Open WebUI

瀏覽器開啟 `http://127.0.0.1:3000`，以 `webui_admin_email` 與 `webui_admin_password` 登入，模型選「資料分析」。要從其他電腦連線時，把 `webui_bind` 改成 `0.0.0.0` 後重跑 playbook。

K8s 的 Service 是 ClusterIP 時：

```bash
kubectl -n elastic-mcp port-forward service/open-webui 3000:8080
```

其他人的帳號由管理員在 Admin Panel → Users 建立，都能使用「資料分析」模型與 es-mcp。

### 新增 pipeline

把 `pipeline-<名稱>/SKILL.md` 放進 `skills_dir`，格式見 [skills/README.md](../skills/README.md)。

| client | 何時生效 |
| :--- | :--- |
| opencode | 下次執行 `docker compose run --rm opencode` |
| Hermes | `docker compose restart hermes` 之後 |
| Open WebUI | 重跑 playbook 之後（Skill 存在它的資料庫） |

### 新增資料集

1. 產生草稿，合併到 `datasets.yaml`，再用本地 LLM 補說明與找關聯鍵，檢查後貼回：見 [real-env-adaptation.md](real-env-adaptation.md) 第 1、2 節。
2. 把新的索引加到 Kibana 的 role（第 2 步）。
3. 重跑 playbook。`datasets.yaml` 有變更時會重新啟動 es-mcp。

### 更新版本

1. 依第 1.1、1.2 步解開新的套件並載入映像。
2. 更新 repo，保留你改過的 `main.yml`：

   ```bash
   cd ~/elastic-stack-mcp
   git pull --rebase --autostash
   ```

3. `main.yml` 的映像 tag 有變時改成新的 tag，重跑 playbook。通用 Skill 有更新時，重新複製 `skills/elastic-query-basics` 到 `skills_dir`。

### 手動匯入 Open WebUI 的 Skill

只有 playbook 顯示管理員無法登入時需要：

1. Workspace → Skills → Import，選取 `~/packages/skills/` 中的 zip；自己寫的 Skill 把目錄壓成 zip。
2. Workspace → Models → 「資料分析」，勾選這些 Skill 與 es-mcp 工具。
