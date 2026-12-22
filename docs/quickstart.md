# 上手教學：從零到第一次分析

用一組範例環境從頭做一次：打包、匯入、建立唯讀帳號、填設定、部署、讓模型分析一個 IP，最後接上自己的索引。以 Docker 部署為主，K8s 只列不同的地方（第 9 節）。

每一步的完整選項與排查方式在 [setup.md](setup.md)；這份只走最常用的路線。

> 範例中的工具輸出是實際執行擷取的，時間與數字會依你的資料不同。模型整理出的報告標為「範例」，實際內容依模型而定。

## 0. 範例環境

| 角色 | 範例值 | 說明 |
| :--- | :--- | :--- |
| 聯網端 | `build01` | 能連外網，用來打包；需要 Docker、git、python3、curl |
| 部署主機 | `analyst01`（10.0.0.20），使用者 `ops` | airgap 內，Debian 13 amd64，Docker 29、Compose v5、ansible-core 2.19；`ops` 可以執行 docker |
| Elasticsearch | `https://es01.corp.example:9200`，9.4.2，Basic 授權 | 已有 Suricata 8 原生 EVE 索引：`alert-rollover-*`、`http-rollover-*`、`mail-rollover-*`、`sip-rollover-*`、`ike-rollover-*` |
| 模型服務 | `http://gpu01.corp.example:8000/v1`，模型 `qwen4` | vLLM，context 至少 65536，啟用 tool calling，見 [clients/vllm](../clients/vllm/README.md) |
| ES 的 CA | `/home/ops/certs/es-ca.crt` | 簽發 ES 憑證的 CA；沒有時留空，不驗證憑證 |

開始前先在部署主機確認：

```bash
docker version --format '{{.Server.Version}}'     # 29.x
docker compose version --short                    # 5.x
ansible --version | head -1                       # ansible [core 2.19.x]
curl -sk https://es01.corp.example:9200 -o /dev/null -w '%{http_code}\n'   # 401：連得到，只是還沒帶帳號
curl -s http://gpu01.corp.example:8000/v1/models | python3 -m json.tool | grep '"id"'   # 有 "qwen4"
```

任何一項不符，先處理環境再往下。

## 1. 打包與匯入

### 1.1 聯網端打包

```bash
git clone <repo 位址> elastic-stack-mcp && cd elastic-stack-mcp
scripts/download.sh project clients bin      # 不在離線端跑測試時省略 test
ls -lh elastic-stack-mcp-airgap-*.tar*
```

預期：產生 `elastic-stack-mcp-airgap-<日期>.tar` 與同名 `.sha256`，約 3.5 GB。把兩個檔案帶進 airgap，放到 `analyst01` 的 `~`。

### 1.2 部署主機匯入

```bash
cd ~
sha256sum -c elastic-stack-mcp-airgap-*.tar.sha256
tar -xf elastic-stack-mcp-airgap-*.tar -C ~
for f in ~/packages/images/*.tar.gz; do docker load < "$f"; done
[ -d ~/elastic-stack-mcp ] || git clone ~/packages/repo/elastic-stack-mcp.bundle ~/elastic-stack-mcp
~/elastic-stack-mcp/scripts/verify-offline.sh --steps 1-2 --packages ~/packages
```

預期輸出（節錄）：

```text
elastic-stack-mcp-airgap-20261222.tar: OK
[1] 校驗碼（SHA256SUMS）
  ok: <N> 個檔案
[2] 映像已載入（MANIFEST）
  ok: es-mcp:dev
  ok: ghcr.io/open-webui/open-webui:v0.14.0
  ok: nousresearch/hermes-agent:v1.0.1
  ok: ghcr.io/anomalyco/opencode:1.19.6
通過：第 1,2 步
```

## 2. 準備設定檔

```bash
mkdir -p ~/elastic-mcp-config/skills
cp -n ~/elastic-stack-mcp/examples/suricata/datasets.yaml ~/elastic-mcp-config/
cp -rn ~/elastic-stack-mcp/skills/elastic-query-basics ~/elastic-stack-mcp/examples/suricata/skills/* ~/elastic-mcp-config/skills/
ls ~/elastic-mcp-config/skills
```

預期：

```text
elastic-query-basics  pipeline-ip-cross-protocol  pipeline-ip-topology  pipeline-security-sweep
```

`~/elastic-mcp-config` 是你自己的設定，之後改欄位說明、加 pipeline 都在這裡改；playbook 只讀取，不會覆蓋。

## 3. 唯讀帳號

### 3.1 先填兩個變數，讓 playbook 產生 role

```bash
cd ~/elastic-stack-mcp/ansible
install -m 0600 group_vars/all/secrets.example.yml group_vars/all/secrets.yml
```

編輯 `group_vars/all/main.yml`，先填 `datasets_file` 與 `skills_dir`（其餘在第 4 節填）：

```yaml
datasets_file: /home/ops/elastic-mcp-config/datasets.yaml
skills_dir: /home/ops/elastic-mcp-config/skills
```

```bash
ansible-playbook deploy-docker.yml --tags es-role
cat ~/elastic-mcp/es-role.txt
```

預期：role 的索引就是 `datasets.yaml` 中所有資料集的 `index`。

```console
PUT _security/role/es-mcp-reader
{
  "cluster": [],
  "indices": [{
    "names": ["alert-rollover-*", "http-rollover-*", "mail-rollover-*", "sip-rollover-*", "ike-rollover-*"],
    "privileges": ["read", "view_index_metadata"]
  }]
}
```

### 3.2 在 Kibana 建立 role 與 user

Kibana → Dev Tools，用管理員登入，貼上 `es-role.txt` 的內容執行，再建立使用者（密碼自訂，範例用 `<reader 密碼>`）：

```console
PUT _security/user/es-mcp-reader
{
  "password": "<reader 密碼>",
  "roles": ["es-mcp-reader"]
}
```

預期：兩次都回 `"created": true`（重跑時是 `false`，代表已更新）。

### 3.3 確認帳號只能讀

在部署主機執行：

```bash
read -rs PW && export PW            # 輸入 reader 密碼，不會留在 shell 歷史
curl -s --cacert ~/certs/es-ca.crt -u "es-mcp-reader:$PW" \
  https://es01.corp.example:9200/_security/_authenticate?filter_path=username,roles
curl -s --cacert ~/certs/es-ca.crt -u "es-mcp-reader:$PW" -H 'Content-Type: application/json' \
  https://es01.corp.example:9200/_security/user/_has_privileges \
  -d '{"index":[{"names":["alert-rollover-*"],"privileges":["read","view_index_metadata","write"]}]}'
unset PW
```

預期：

```text
{"username":"es-mcp-reader","roles":["es-mcp-reader"]}
{"username":"es-mcp-reader","has_all_requested":false,"cluster":{},"index":{"alert-rollover-*":{"read":true,"view_index_metadata":true,"write":false}},"application":{}}
```

`read`、`view_index_metadata` 是 `true`，`write` 是 `false`，就是對的。401 表示密碼錯；`read` 是 `false` 表示 role 的 `names` 和實際索引名稱不符。

## 4. 填設定

`group_vars/all/main.yml`，範例環境要改的只有這幾行：

```yaml
datasets_file: /home/ops/elastic-mcp-config/datasets.yaml
skills_dir: /home/ops/elastic-mcp-config/skills
es_url: https://es01.corp.example:9200
es_username: es-mcp-reader
es_ca_file: /home/ops/certs/es-ca.crt
vllm_base_url: http://gpu01.corp.example:8000/v1
vllm_model: qwen4
```

`group_vars/all/secrets.yml`：

```yaml
es_password: "<reader 密碼>"
es_api_key: ""
vllm_api_key: ""              # vLLM 有設 --api-key 時才填
webui_admin_password: "<Open WebUI 管理員密碼>"
```

| 情況 | 改什麼 |
| :--- | :--- |
| 不需要某個 client | `webui_enabled`、`hermes_enabled`、`opencode_enabled` 改 `false` |
| 容器內解析不到 `es01.corp.example` | `docker_extra_hosts: ["es01.corp.example:10.0.0.11"]` |
| 其他電腦要開 Open WebUI | `webui_bind: 0.0.0.0` |
| 要分辨是哪個 client 查的 | `es_mcp_auth_token: true` |
| 資料量很大（每天上億筆） | 改 `datasets.yaml` 的 `limits`，見 [real-env-adaptation.md](real-env-adaptation.md) 第 7 節 |

## 5. 部署與驗證

```bash
cd ~/elastic-stack-mcp/ansible
ansible-playbook deploy-docker.yml
```

第一次約 3～5 分鐘（Open WebUI 初始化最久）。最後的「驗證結果」會列出每一步，範例環境的預期輸出：

```text
[3] ES 認證與憑證驗證
  ok: 以帳號 es-mcp-reader 認證成功
  ok: 不帶 CA 時 TLS 驗證失敗（curl 60）
[4] 權限與資料集（/home/ops/elastic-mcp-config/datasets.yaml）
  ok: ES 認證成功：es-mcp-reader（realm）
  ok: 權限只有 datasets.yaml 中索引的 read 與 view_index_metadata
  ok: alert：1 個索引、14 筆，時間欄位 @timestamp
  警告: alert：fields 中不存在的欄位：community_id
  ok: http：1 個索引、64 筆，時間欄位 @timestamp
  …
[6] HTTP：http://127.0.0.1:8080
  ok: /healthz 與 tools/list（沒有 client 認證）
[7] 模型：qwen4（http://gpu01.corp.example:8000/v1）
  ok: /v1/models 有 qwen4，max_model_len ≥ 65536
  ok: 模型以 tool_calls 呼叫 get_field_catalog，參數符合 schema
[8] client：webui,hermes,opencode
  ok: opencode：es-mcp 已連線，4 個 Skill
  ok: Hermes：6 個工具，4 個 Skill
  ok: Open WebUI：6 個工具、4 個 Skill
通過：第 3,4,6,7,8 步
```

各步驟在檢查什麼：

| 步驟 | 檢查 | 失敗時先看 |
| :--- | :--- | :--- |
| 3 | 帳號密碼正確、ES 憑證由 `es_ca_file` 的 CA 簽發 | 401 是密碼；憑證錯誤是 CA 檔不對；連不上是 DNS 或防火牆 |
| 4 | role 只有這些索引的唯讀權限；每個資料集有索引、有資料、時間欄位正確 | 「警告」不會讓部署失敗，代表 `datasets.yaml` 寫了實際資料沒有的欄位，之後再修 |
| 6 | es-mcp 啟動、工具清單正確 | `docker compose logs es-mcp`（在 `~/elastic-mcp`） |
| 7 | 模型存在、context 夠長、會用 tool calling | vLLM 的 `--enable-auto-tool-choice`、`--tool-call-parser` |
| 8 | 每個 client 連得到 es-mcp、看得到所有 Skill | 訊息會指出是哪個 client 缺了什麼 |

完整的失敗對照見 [setup.md](setup.md) 的「驗證失敗時」。修正後直接重跑 playbook，已完成的部分不會重做。

## 6. 第一次分析

範例情境：告警顯示外部 IP `45.33.10.20` 在掃描內部的 `10.0.10.5`，想知道它做了什麼、有沒有成功。

### 6.1 opencode：指定 IP 的分析

```bash
cd ~/elastic-mcp
docker compose run --rm opencode
```

按 Tab 切到 `data-analyst`，輸入：

```text
分析 45.33.10.20 過去 24 小時在各協定的活動，依連線整理告警前後發生的事
```

模型會依描述選用 `pipeline-ip-cross-protocol`，依序呼叫下列工具。畫面上看得到每次呼叫與結果，以下是實際輸出的節錄。

**① `summarize_by_key`**：各協定有多少筆、Top 值。

```text
| 資料集 | 筆數 | 首次 | 最後 |
|---|---|---|---|
| alert | 13 | 2026-12-22T08:51:17.453Z | 2026-12-22T09:20:17.453Z |
| http | 20 | 2026-12-22T08:51:17.453Z | 2026-12-22T09:00:17.453Z |
| ike | 0 |  |  |
| mail | 0 |  |  |
| sip | 0 |  |  |

| 資料集 | 相關欄位 | Top 值（筆數） |
|---|---|---|
| alert | alert.signature | ET SCAN Nikto Web Scanner (10)、ET EXPLOIT Apache Struts OGNL RCE (3) |
| alert | dest_ip | 10.0.10.5 (13) |
| http | http.http_user_agent | Mozilla/5.00 (Nikto/2.5.0) (20) |
```

**② `run_guarded_esql`**：告警明細。es-mcp 會補上時間範圍與 `LIMIT`，並把實際執行的 ES|QL 附在結果裡。

```text
> 索引：alert-rollover-*｜回傳 5 列（已達上限 5 列，可能還有更多）
| @timestamp | flow_id | src_ip | dest_ip | dest_port | alert.signature_id | alert.signature | alert.severity | alert.action |
|---|---|---|---|---|---|---|---|---|
| 2026-12-22T09:20:17.453Z | 900000 | 45.33.10.20 | 10.0.10.5 | 8080 | 2024001 | ET EXPLOIT Apache Struts OGNL RCE | 1 | allowed |
| 2026-12-22T09:00:17.453Z | 900003 | 45.33.10.20 | 10.0.10.5 | 8080 | 2001219 | ET SCAN Nikto Web Scanner | 2 | blocked |
```

**③ `correlate_by_key`**：用告警的 `flow_id` 找同一條連線的 http 等事件，串成時間軸。

**範例**報告（模型整理）：

```text
## 判讀
- 08:51～09:00（台北 16:51～17:00）45.33.10.20 以 Nikto 掃描 portal.corp.example（10.0.10.5），
  10 筆告警全部 blocked，http 20 筆皆為 404。（步驟 1、2）
- 09:16～09:20 改送 Apache Struts OGNL RCE，3 筆嚴重度 1 且 allowed：規則命中但沒有被擋，優先處理。（步驟 2）
- 建議：檢查 10.0.10.5 在 09:16 之後的對外連線與程序紀錄。
```

結果中的 `<<<UNTRUSTED_DATA` 區塊是 log 原文。攻擊者可以把文字寫進 URL 或 User-Agent，模型被要求只當資料、不照著做。

### 6.2 往外展開：通聯拓撲

接著想知道 `10.0.10.5` 之後又連到哪裡：

```text
用 pipeline-ip-topology 從 45.33.10.20 展開 2 層通聯
```

每一層是一次 `run_guarded_esql`，查詢寫在 Skill 裡，模型只換 `params` 中的 IP。第 1 層的實際結果：

```text
| events | protocols | first_seen | last_seen | peer | direction |
|---|---|---|---|---|---|
| 33 | [alert, http] | 2026-12-22T08:51:17.453Z | 2026-12-22T09:20:17.453Z | 10.0.10.5 | out |
```

第 2 層從 `10.0.10.5` 再查一次，時間縮到這條邊的前後 1 小時；回傳滿 10 個對象的節點會標成樞紐，不再往下展開。

### 6.3 Hermes：每天自動巡檢

```bash
cd ~/elastic-mcp
docker compose exec hermes hermes cron create --deliver local --skill pipeline-security-sweep "0 9 * * *" "巡檢過去 24 小時，內部網域 corp.example"
docker compose exec hermes hermes cron list
```

每天 9 點跑一次（依 Hermes 容器的時區，沒有另外設定時是 UTC），報告存成 Markdown：

```bash
ls -t ~/elastic-mcp/hermes/data/cron/output/*/*.md | head -3
less "$(ls -t ~/elastic-mcp/hermes/data/cron/output/*/*.md | head -1)"
```

想馬上看一次結果，不用等排程：

```bash
docker compose exec hermes hermes chat -q "用 pipeline-security-sweep 巡檢過去 24 小時，內部網域 corp.example"
```

資料量大時改成每小時跑、巡檢 1 小時，見 [real-env-adaptation.md](real-env-adaptation.md) 第 7 節。

### 6.4 Open WebUI

瀏覽器開 `http://127.0.0.1:3000`（`webui_bind: 0.0.0.0` 時用 `http://10.0.0.20:3000`），以 `webui_admin_email` 與 `webui_admin_password` 登入，模型選「資料分析」，問法與 opencode 相同。其他人的帳號在 Admin Panel → Users 建立。

### 6.5 護欄長什麼樣子

模型寫出太大的查詢時，es-mcp 會拒絕並說明原因，模型依訊息改寫後重試。例如沒有 STATS 卻查 30 天：

```text
時間範圍超過上限 1 天，請縮小範圍。沒有 STATS 的明細查詢上限是 1 天；要看更長的期間請改用 STATS 彙總（上限 7 天）。
```

上限都在 `datasets.yaml` 的 `limits`。

### 6.6 誰查了什麼

```bash
tail -1 ~/elastic-mcp/es-mcp/audit/audit-$(date -u +%F).jsonl | python3 -m json.tool
```

每次工具呼叫一行，記錄 client、工具、參數、結果與耗時：

```json
{"event": "tool_call", "client": "anonymous", "tool": "run_guarded_esql",
 "args": "{\"params\":{\"ip\":\"10.0.10.5\"},\"query\":\"FROM alert-rollover-*, …\",\"time_range\":\"24h\"}",
 "outcome": "ok", "rows": 1, "elapsed_ms": 35}
```

`client` 是 `anonymous` 表示沒有開 `es_mcp_auth_token`。

## 7. 接上自己的資料

範例：防火牆 log 在 `fw-logs-*`，要讓模型也查得到。

### 7.1 把索引加進 role

在 `datasets.yaml` 加資料集前，Kibana 的 role 要先能讀這個索引。最快的做法是在 Dev Tools 把 `fw-logs-*` 加進 `es-mcp-reader` 的 `names` 重新 `PUT`；第 7.4 步完成後，再用 `--tags es-role` 產生一次，確認兩邊一致。

### 7.2 產生草稿

```bash
cd ~/elastic-mcp
docker compose exec -T es-mcp es-mcp init-dataset --name fw --index "fw-logs-*" > ~/elastic-mcp-config/fw.yaml
cat ~/elastic-mcp-config/fw.yaml
```

實際輸出：

```yaml
# 由 1 個索引的 mapping 產生。補上 description 與 fields 的說明，刪掉不需要說明的欄位。
datasets:
  fw:
    index: "fw-logs-*"
    description: ""
    time_field: "@timestamp"  # 推測值，其他 date 欄位：ingest_time
    fields:
      "@timestamp": ""  # date
      action: ""  # text
      action.keyword: ""  # keyword，可聚合
      bytes: ""  # long
      dst.ip: ""  # text
      dst.ip.keyword: ""  # keyword，可聚合
      dst.port: ""  # long
      ingest_time: ""  # date
      rule_id: ""  # long
      src.ip: ""  # text
      src.ip.keyword: ""  # keyword，可聚合
      src.port: ""  # long
      user: ""  # text
      user.keyword: ""  # keyword，可聚合
    hidden_fields: []   # 只能過濾、不回傳的欄位
    summary_fields: []  # correlate_by_key 每筆顯示的欄位
    top_fields: []      # summarize_by_key 統計 Top 值的欄位，最多 2 個
```

讀草稿時注意：

- **時間欄位**：`time_field` 是推測值。這裡有 `@timestamp`（事件時間）和 `ingest_time`（寫入時間），要選事件時間。
- **型別**：`src.ip` 是 text 而不是 ip，代表這個索引沒有 index template，ES 用動態 mapping 猜的。可以照用（比對時用 `.keyword`），但 CIDR 查詢與 `ip` 關聯鍵用不了；長期建議請 ES 管理者建 template，把它設成 `ip`。
- **text 與 keyword**：說明寫在 `.keyword` 那一個即可，text 那一個刪掉。

### 7.3 補說明

把草稿 `datasets:` 底下的 `fw:` 整段貼進 `~/elastic-mcp-config/datasets.yaml` 的 `datasets:` 下，重跑 playbook 讓 es-mcp 認得它。再讓本地模型依實際值補說明：開 opencode 的 `data-analyst`，貼上 [real-env-adaptation.md](real-env-adaptation.md) 第 2 節的 prompt 並附上草稿。

補完後大致像這樣（說明寫意思、單位、代碼值）：

```yaml
  fw:
    index: "fw-logs-*"
    description: 邊界防火牆的連線紀錄，每條連線一筆
    time_field: "@timestamp"
    fields:
      "@timestamp": 連線時間（UTC）
      action.keyword: 處置，allow 或 deny
      bytes: 傳輸量，位元組
      dst.ip.keyword: 目的 IP
      dst.port: 目的 port
      rule_id: 命中的防火牆規則編號
      src.ip.keyword: 來源 IP
      src.port: 來源 port
      user.keyword: 已認證的使用者帳號，未認證時為空
    summary_fields: [src.ip.keyword, dst.ip.keyword, dst.port, action.keyword, rule_id]
    top_fields: [action.keyword, dst.ip.keyword]
```

要和 Suricata 的 IP 一起關聯時，把欄位加進 `keys`。`src.ip` 是 text，型別不同的欄位不能放進 `ip` 鍵，另外定義一個 keyword 鍵：

```yaml
keys:
  host_ip:
    description: 主機 IP（字串比對）
    type: keyword
    fields: { fw: [src.ip.keyword, dst.ip.keyword] }
```

### 7.4 驗證

```bash
cd ~/elastic-stack-mcp/ansible && ansible-playbook deploy-docker.yml
cd ~/elastic-mcp && docker compose exec -T es-mcp es-mcp check-datasets
```

預期多一行 `ok: fw：1 個索引、…筆，時間欄位 @timestamp`。出現「警告：fields 中不存在的欄位」時，把該欄位改名或刪掉。

### 7.5 寫第一個 pipeline

固定的分析流程寫成 `~/elastic-mcp-config/skills/pipeline-<名稱>/SKILL.md`。最快的做法是複製範例改：

```bash
cp -r ~/elastic-mcp-config/skills/pipeline-ip-topology ~/elastic-mcp-config/skills/pipeline-fw-deny
```

改 frontmatter 的 `name`（等於資料夾名稱）與 `description`（模型靠它選用），再改步驟與 ES|QL。格式與必備段落見 [skills/README.md](../skills/README.md)，ES|QL 寫法見 `elastic-query-basics`。

寫完先不用模型，直接跑 Skill 中所有 ES|QL 確認都能執行：[real-env-adaptation.md](real-env-adaptation.md) 第 6 節的 `run_esql_blocks.py`。全部 `ok` 後重跑 playbook，各 client 就看得到新的 pipeline（opencode 下次啟動生效，Hermes 要 `docker compose restart hermes`）。

## 8. 常見問題

| 症狀 | 原因 | 處理 |
| :--- | :--- | :--- |
| `FAIL [3]`：`_authenticate 回 HTTP 401` | `secrets.yml` 的 `es_password` 錯 | 修正後重跑 |
| `FAIL [3]`：憑證錯誤 | `es_ca_file` 不是簽發 ES 憑證的 CA | ECK 的 CA 在 Secret `<cluster>-es-http-certs-public` 的 `ca.crt` |
| `FAIL [4]`：缺少或多了權限 | role 的 `names` 與 `datasets.yaml` 不同 | 重跑 `--tags es-role`，把 `es-role.txt` 貼到 Kibana |
| `FAIL [4]`：找不到符合的索引 | `index` 寫錯，或 role 沒有這個 pattern | 在 Kibana 的 Discover 確認索引名稱 |
| `FAIL [7]` | vLLM 沒開 tool calling 或 context 不足 | 對照 [clients/vllm](../clients/vllm/README.md) 的參數 |
| 模型把工具呼叫寫成一般文字 | vLLM 的 `--tool-call-parser` 與模型不符 | 同上 |
| 模型一直說查不到 | 時間範圍內沒有資料，或欄位寫錯 | 看稽核檔的 `args`；用 `get_field_catalog` 確認欄位 |
| 結果開頭有「輸出已截斷」 | 超過 `max_output_chars` | 請模型加條件、改用 STATS，或調整 `limits` |
| 結果開頭有「結果不完整」 | 部分 shard 查詢失敗 | 看 ES 叢集健康狀態，或縮小時間範圍 |
| 查詢常逾時 | 資料量大、時間範圍太長 | 套用 [real-env-adaptation.md](real-env-adaptation.md) 第 7 節的大量資料範本 |
| 新的 pipeline 沒出現 | client 還沒重新載入 | opencode 重新啟動；Hermes `docker compose restart hermes`；Open WebUI 重跑 playbook |
| Open WebUI 驗證「略過」 | 管理員密碼在網頁上改過 | 把新密碼填進 `secrets.yml` 後重跑 |

## 9. 部署到 K8s 時的差異

流程相同，只有這些不同：

1. **映像推到內部 registry**：見 [setup.md](setup.md) 第 1.3 步。
2. **`main.yml` 多填**：
   ```yaml
   k8s_namespace: elastic-mcp
   k8s_es_mcp_image: registry.internal/es-mcp:dev
   k8s_webui_image: registry.internal/open-webui:v0.14.0
   ```
   本機還要用 opencode 或 Hermes 時，再填 `k8s_es_mcp_service_type: NodePort`、`k8s_es_mcp_allowed_cidrs: ["10.0.0.20/32"]`、`k8s_es_mcp_url: http://<執行 es-mcp 的節點 IP>:30080`；不用時把 `hermes_enabled`、`opencode_enabled` 改成 `false`。
3. **部署**：`ansible-playbook deploy-k8s.yml`，驗證輸出與第 5 節相同。
4. **日常指令**：
   - Open WebUI：`kubectl -n elastic-mcp port-forward service/open-webui 3000:8080` 後開 `http://127.0.0.1:3000`
   - 產生草稿：`kubectl -n elastic-mcp exec deployment/es-mcp -- es-mcp init-dataset --name fw --index "fw-logs-*"`
   - 稽核：`kubectl -n elastic-mcp logs -l app.kubernetes.io/name=es-mcp | grep '"target":"audit"'`
