# elastic-stack-mcp

讓分析人員在 opencode、Open WebUI、Hermes 中用自然語言查詢 Elasticsearch 裡的 Suricata 資料。全程唯讀，可在 airgap 環境使用。

架構圖：用瀏覽器開啟 [docs/architecture.html](docs/architecture.html)。

## 組成

| 部分 | 是什麼 | 放在哪裡 |
| :--- | :--- | :--- |
| **es-mcp**（`es-mcp/`） | MCP server，提供 5 個唯讀查詢工具，擋掉危險或過大的查詢 | Docker 容器：K8s 共用服務，或 client 本機啟動 |
| **Skill**（`skills/elastic-query-basics/`） | 教模型「怎麼查」：先看欄位、ES\|QL 寫法、時間範圍、出錯重試 | 匯入 client |
| **Pipeline**（`pipelines/`） | 一個分析任務的固定步驟與輸出格式，例如「給 IP，查五個協定並依連線串成時間軸」 | 匯入 client（agent 指示或 system prompt） |

查詢時：client 把 Skill 與 Pipeline 交給模型 → 模型決定呼叫哪個 es-mcp 工具 → es-mcp 檢查後以唯讀 API key 查 Elasticsearch → 結果回到模型整理成報告。

## 需要自備

| 項目 | 版本 |
| :--- | :--- |
| Elasticsearch / Kibana（Basic 授權），Suricata 8 原生 EVE 資料在 `alert` / `http` / `mail` / `sip` / `ike` 的 `-rollover-*` 索引 | 9.4.2 |
| 部署主機：Debian 13 amd64、Docker、Compose | Docker 29、Compose v5 |
| 模型服務（OpenAI 相容 API，模型需支援 function calling），例如 vLLM | vLLM v0.35.0 |
| Kubernetes 與 kubectl（共用 HTTP 服務才需要） | 依現有環境 |
| client：Open WebUI、opencode、Hermes Agent | Open WebUI v0.14.0、opencode 1.19.6、Hermes Agent v1.0.1 |

不使用：Agent Builder、`elastic` CLI、官方 `docker.elastic.co/mcp/elasticsearch`、任何付費功能。

## 使用流程

### 1. 聯網端打包

```bash
scripts/download.sh
```

建置 es-mcp 映像、下載 client 映像、把 Skill 打包成 zip、把 repo（含 `skills/`、`pipelines/`、`clients/`）存成 git bundle，最後產出 `elastic-stack-mcp-airgap-<日期>.tar`。把這個 tar 與 `.sha256` 帶進 airgap 環境。詳見 [download.md](download.md)。

### 2. 離線端匯入

解開 tar、`docker load` 載入映像、從 bundle `git clone` 出 repo。es-mcp 映像已建好，不需要建置。詳見 [download.md](download.md) 的「離線端」。

### 3. 建立唯讀 API key 並驗證

1. 依 [docs/real-env-adaptation.md](docs/real-env-adaptation.md) 建立唯讀 API key、取得 ES 的 CA，確認索引與欄位。
2. 執行 `packages/verify-offline.sh`：檢查檔案完整、映像、ES 連線、API key 權限、es-mcp 可正常回應。

### 4. 選擇 es-mcp 的執行方式

| 方式 | 適合 | 做法 |
| :--- | :--- | :--- |
| **HTTP**（K8s 共用服務） | 多人共用；Open WebUI 只能用這種 | 依 [es-mcp/README.md](es-mcp/README.md) 的「K8s」部署，為每個 client 發一組 token |
| **stdio**（client 本機啟動） | 個人在自己的主機上用 opencode 或 Hermes | 不用部署；client 每次自己執行 `docker run -i --rm es-mcp:dev` |

### 5. 設定 client，匯入 Skill 與 Pipeline

| client | 連 es-mcp | 匯入 Skill | 匯入 Pipeline |
| :--- | :--- | :--- | :--- |
| [opencode](clients/opencode/README.md) | `opencode.local.json`（stdio）或 `opencode.remote.json`（HTTP） | 複製 `skills/elastic-query-basics` 到 `.opencode/skills/` | 複製 `pipelines/`；`soc-analyst` agent 會引用 |
| [Open WebUI](clients/open-webui/README.md) | Admin Settings → External Tools（HTTP） | Workspace → Skills → Import `elastic-query-basics.zip` | 貼進 Model 的 system prompt |
| [Hermes](clients/hermes/README.md) | `config.http.yaml` 或 `config.stdio.yaml` | 複製到 `~/.hermes/skills/` | 排程提示詞引用 workflow |

### 6. 開始分析

例如在 opencode 切到 `soc-analyst` agent 後輸入：

```text
分析 203.0.113.10 過去 24 小時在各協定的活動，依連線整理告警前後發生的事
```

模型會依 `pipelines/example-security-analysis/workflow.md` 依序呼叫 `pivot_entity_summary` → `run_guarded_esql` → `correlate_by_flow`，輸出時間軸與結論。

## 修改

| 要改的 | 看哪裡 |
| :--- | :--- |
| 新增分析任務 | [pipelines/README.md](pipelines/README.md) |
| 調整 Skill | `skills/elastic-query-basics/SKILL.md` |
| es-mcp 程式、建置、測試、相依 | [es-mcp/README.md](es-mcp/README.md) |
| 版本與下載內容 | [download.md](download.md) |

所有建置與測試都在 Docker 內執行：`es-mcp/scripts/dev.sh test`。
