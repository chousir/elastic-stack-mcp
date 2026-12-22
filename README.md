# elastic-stack-mcp

讓分析人員在 opencode、Open WebUI、Hermes 中用自然語言查詢 Elasticsearch。全程唯讀，可在 airgap 環境使用。

要查哪些索引、欄位的意思、資料集之間怎麼關聯，都寫在一份 `datasets.yaml`，不需改程式。查詢只有 ES|QL，不提供 DSL。適合取代已停止維護的 `elastic/mcp-server-elasticsearch`，並多了查詢護欄、輸出控制、資料隔離與稽核。

**第一次使用：照 [docs/quickstart.md](docs/quickstart.md) 從打包、部署做到第一次分析，每一步附預期輸出。**

架構圖：用瀏覽器開啟 [docs/architecture.html](docs/architecture.html)。

## 組成

| 部分 | 是什麼 | 放在哪裡 |
| :--- | :--- | :--- |
| **es-mcp**（`es-mcp/`） | MCP server，提供 6 個唯讀查詢工具，擋掉危險或過大的查詢 | Docker 或 K8s |
| **通用 Skill**（`skills/elastic-query-basics/`） | 教模型「怎麼查」：先看欄位、ES\|QL 寫法、時間範圍、出錯重試 | `skills_dir`，由 playbook 部署到 client |
| **`datasets.yaml`** | 資料集、欄位說明、關聯鍵與上限，由使用者撰寫 | 掛載到 es-mcp |
| **pipeline Skill**（`pipeline-*/`） | 一個分析任務的固定步驟與輸出格式；模型依描述選用 | 同上 |
| **playbook**（`ansible/`） | 把 es-mcp、Open WebUI、opencode、Hermes 部署到 Docker 或 K8s，並驗證 | 部署主機 |

範例：

| 目錄 | 資料 |
| :--- | :--- |
| `examples/suricata/` | Suricata 8 原生 EVE 事件，5 個索引；含兩個 pipeline：「給 IP，查五個協定並依連線串成時間軸」與「一段時間內的多項資安巡檢」 |
| `examples/orders/` | 訂單、出貨，以及沒有時間欄位的商品主檔 |

查詢時：client 把 Skill 的名稱與描述交給模型 → 模型載入符合的 pipeline → 模型決定呼叫哪個 es-mcp 工具 → es-mcp 檢查後以唯讀帳號查 Elasticsearch → 結果回到模型整理成報告。

## 需要自備

| 項目 | 版本 |
| :--- | :--- |
| Elasticsearch / Kibana（Basic 授權） | 9.4.2 |
| 部署主機：Debian 13 amd64、Docker、Compose、Ansible | Docker 29、Compose v5、ansible-core 2.19 |
| 模型服務（OpenAI 相容 API，模型需支援 function calling），例如 vLLM | 含 `qwen4` parser 的 vLLM，見 [clients/vllm](clients/vllm/README.md) |
| Kubernetes、kubectl 與內部 registry（部署到 K8s 才需要） | 依現有環境 |
| client：Open WebUI、opencode、Hermes Agent | Open WebUI v0.14.0、opencode 1.19.6、Hermes Agent v1.0.1 |

不使用：Agent Builder、`elastic` CLI、官方 `docker.elastic.co/mcp/elasticsearch`、任何付費功能。

## 使用流程

### 1. 聯網端打包

```bash
scripts/download.sh
```

建置 es-mcp 映像、下載 client 映像、把每個 Skill 打包成 zip、把 repo 存成 git bundle，最後產出 `elastic-stack-mcp-airgap-<日期>.tar`。把這個 tar 與 `.sha256` 帶進 airgap 環境。詳見 [download.md](download.md)。

### 2. 離線端部署

第一次部署照 [docs/quickstart.md](docs/quickstart.md) 走一遍；完整選項與排查見 [docs/setup.md](docs/setup.md) 四步：匯入映像 → 在 Kibana 建立唯讀使用者 → 修改變數 → 執行 playbook。

```bash
ansible-playbook deploy-docker.yml    # 或 deploy-k8s.yml
```

playbook 產生設定、啟動服務並驗證到每個 client。日常使用、新增 pipeline 與更新版本也在同一份文件。

### 3. 開始分析

以 `examples/suricata` 為例，在 opencode 切到 `data-analyst` agent 後輸入：

```text
分析 203.0.113.10 過去 24 小時在各協定的活動，依連線整理告警前後發生的事
```

模型會選用 `pipeline-ip-cross-protocol`，依序呼叫 `summarize_by_key` → `run_guarded_esql` → `correlate_by_key`，輸出時間軸與結論。

## 修改

| 要改的 | 看哪裡 |
| :--- | :--- |
| 新增分析任務、調整 Skill | [skills/README.md](skills/README.md) |
| 索引、欄位說明、關聯鍵與上限（`datasets.yaml`） | [docs/real-env-adaptation.md](docs/real-env-adaptation.md) |
| 部署設定 | `ansible/group_vars/all/main.yml` |
| client 的設定方式 | [opencode](clients/opencode/README.md)、[Open WebUI](clients/open-webui/README.md)、[Hermes](clients/hermes/README.md)、[vLLM](clients/vllm/README.md) |
| es-mcp 程式、建置、測試、相依 | [es-mcp/README.md](es-mcp/README.md) |
| 版本與下載內容 | [download.md](download.md) |

所有建置與測試都在 Docker 內執行：`es-mcp/scripts/dev.sh test`。
