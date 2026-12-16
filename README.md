# elastic-stack-mcp

讓分析人員在 opencode、Open WebUI、Hermes 中用自然語言查詢 Elasticsearch 裡的 Suricata 資料。全程唯讀，可在 airgap 環境使用。

架構圖：用瀏覽器開啟 [docs/architecture.html](docs/architecture.html)。

## 組成

| 部分 | 是什麼 | 放在哪裡 |
| :--- | :--- | :--- |
| **es-mcp**（`es-mcp/`） | MCP server，提供 5 個唯讀查詢工具，擋掉危險或過大的查詢 | Docker 容器：K8s 共用服務，或 client 本機啟動 |
| **通用 Skill**（`skills/elastic-query-basics/`） | 教模型「怎麼查」：先看欄位、ES\|QL 寫法、時間範圍、出錯重試 | 匯入 client |
| **pipeline Skill**（`skills/pipeline-*/`） | 一個分析任務的固定步驟與輸出格式，例如「給 IP，查五個協定並依連線串成時間軸」；模型依描述選用 | 匯入 client |

查詢時：client 把 Skill 的名稱與描述交給模型 → 模型載入符合的 pipeline → 模型決定呼叫哪個 es-mcp 工具 → es-mcp 檢查後以唯讀 API key 查 Elasticsearch → 結果回到模型整理成報告。

## 需要自備

| 項目 | 版本 |
| :--- | :--- |
| Elasticsearch / Kibana（Basic 授權），Suricata 8 原生 EVE 資料在 `alert` / `http` / `mail` / `sip` / `ike` 的 `-rollover-*` 索引 | 9.4.2 |
| 部署主機：Debian 13 amd64、Docker、Compose | Docker 29、Compose v5 |
| 模型服務（OpenAI 相容 API，模型需支援 function calling），例如 vLLM | 含 `qwen4` parser 的 vLLM，見 [clients/vllm](clients/vllm/README.md) |
| Kubernetes 與 kubectl（共用 HTTP 服務才需要） | 依現有環境 |
| client：Open WebUI、opencode、Hermes Agent | Open WebUI v0.14.0、opencode 1.19.6、Hermes Agent v1.0.1 |

不使用：Agent Builder、`elastic` CLI、官方 `docker.elastic.co/mcp/elasticsearch`、任何付費功能。

## 使用流程

### 1. 聯網端打包

```bash
scripts/download.sh
```

建置 es-mcp 映像、下載 client 映像、把每個 Skill 打包成 zip、把 repo 存成 git bundle，最後產出 `elastic-stack-mcp-airgap-<日期>.tar`。把這個 tar 與 `.sha256` 帶進 airgap 環境。詳見 [download.md](download.md)。

### 2. 離線端建立

照 [docs/setup.md](docs/setup.md) 從載入映像做到第一次分析。es-mcp 的執行方式：

| 方式 | 適合 |
| :--- | :--- |
| **HTTP**，單機 Docker（`es-mcp/docker/compose.yaml`） | 沒有 K8s，或測試 |
| **HTTP**，K8s（`es-mcp/kustomization.yaml`） | 多人共用 |
| **stdio** | opencode 直接裝在有 Docker 的主機上，見 [clients/opencode](clients/opencode/README.md) |

client 設定說明：[opencode](clients/opencode/README.md)、[Open WebUI](clients/open-webui/README.md)、[Hermes](clients/hermes/README.md)、[vLLM](clients/vllm/README.md)。

### 3. 開始分析

例如在 opencode 切到 `soc-analyst` agent 後輸入：

```text
分析 203.0.113.10 過去 24 小時在各協定的活動，依連線整理告警前後發生的事
```

模型會選用 `pipeline-ip-cross-protocol`，依序呼叫 `pivot_entity_summary` → `run_guarded_esql` → `correlate_by_flow`，輸出時間軸與結論。

## 修改

| 要改的 | 看哪裡 |
| :--- | :--- |
| 新增分析任務、調整 Skill | [skills/README.md](skills/README.md) |
| 接上真實叢集後的索引、欄位與上限調整 | [docs/real-env-adaptation.md](docs/real-env-adaptation.md) |
| es-mcp 程式、建置、測試、相依 | [es-mcp/README.md](es-mcp/README.md) |
| 版本與下載內容 | [download.md](download.md) |

所有建置與測試都在 Docker 內執行：`es-mcp/scripts/dev.sh test`。
