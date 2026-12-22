#!/usr/bin/env bash
# 在沒有外網的環境照 docs/setup.md 執行 deploy-docker.yml，再以假模型驅動 client 查詢 ES。
set -euo pipefail
. "$(dirname "$0")/lab.sh"
start_lab "$hermes_image" "$opencode_image" "$webui_image"

deploy deploy-docker.yml --tags es-role
host cat elastic-mcp/es-role.txt | python3 -I -c '
import json, sys
role = json.loads(sys.stdin.read().split("\n", 1)[1])
assert role == {"cluster": [], "indices": [{"names": [f"{p}-rollover-*" for p in ("alert", "http", "mail", "sip", "ike")], "privileges": ["read", "view_index_metadata"]}]}, role'
host_sh "$(documented 4.1)" > "$tmp/play.log" 2>&1 || { tail -n 80 "$tmp/play.log"; die "第 4.1 步"; }
for text in "以帳號 es-mcp-reader 認證成功" "沒有 client 認證" "opencode：es-mcp 已連線，4 個 Skill" "Hermes：6 個工具，4 個 Skill" "Open WebUI：6 個工具、4 個 Skill"; do
  grep -qF "$text" "$tmp/play.log" || { tail -n 60 "$tmp/play.log"; die "驗證輸出沒有「$text」"; }
done
ok "deploy-docker.yml：帳號密碼、沒有 client token，驗證全部通過"
ids() { compose ps -aq | sort | tr '\n' ' '; }
before=$(ids)
deploy deploy-docker.yml
[[ $(changed) == 0 && $(ids) == "$before" ]] || { grep -B3 '^changed' "$tmp/play.log"; die "重跑有變更：$(changed)"; }
ok "重跑沒有任何變更"

compose ps -q es-mcp | xargs docker exec lab-host docker inspect | python3 -I -c '
import json, sys
c = json.load(sys.stdin)[0]; h = c["HostConfig"]
assert c["Config"]["User"].split(":")[0] not in ("", "0") and h["ReadonlyRootfs"] and h["CapDrop"] == ["ALL"]
assert h["SecurityOpt"] == ["no-new-privileges:true"], h["SecurityOpt"]
assert {b["HostIp"] for p in h["PortBindings"].values() for b in p} == {"127.0.0.1"}'
compose ps -aq | xargs docker exec lab-host docker inspect | grep docker.sock && die "client 掛載了 docker.sock"
compose logs es-mcp > "$tmp/es-mcp.log"
grep -q 'clients are NOT authenticated' "$tmp/es-mcp.log" || die "沒有「未驗證 client」的 log"
! grep -q 'certificate is NOT verified' "$tmp/es-mcp.log" || die "有設定 CA 卻警告未驗證憑證"
ok "es-mcp：非 root、唯讀、只綁 127.0.0.1"

analyse() { # analyse <client 名稱> <稽核 log 中的 client>
  local question="用 pipeline-ip-cross-protocol 分析 203.0.113.10"
  case $1 in
    opencode) compose run --rm -T opencode run --agent data-analyst "$question" > "$tmp/client.log" 2>&1 || die "opencode：$(tail -n 20 "$tmp/client.log")"
      requests es_summarize_by_key > "$tmp/request.json" ;;
    hermes) compose exec -T hermes hermes chat -q "$question" > "$tmp/client.log" 2>&1 || die "Hermes：$(tail -n 20 "$tmp/client.log")"
      requests skill_view > "$tmp/request.json" ;;
  esac
  python3 -I - "$1" "$tmp/request.json" <<'PY' || die "$1 的工具結果不符"
import json, sys
r = json.load(open(sys.argv[2], encoding="utf-8"))
assert r["model"] == "qwen4" and "${" not in str(r["auth"]), r["auth"]
pipeline, pivot = r["results"][0 if sys.argv[1] == "hermes" else 1], r["results"][-1]
assert "跨協定事件關聯" in pipeline, pipeline
assert "| alert | 1 |" in pivot, pivot
if sys.argv[1] == "opencode":
    assert not {"bash", "write", "edit", "webfetch"} & set(r["tools"]), r["tools"]
PY
  compose logs --no-log-prefix es-mcp | grep '"target":"audit"' | grep "\"$2\"" | grep summarize_by_key >/dev/null || die "稽核 log 沒有 $2"
}
analyse opencode anonymous
analyse hermes anonymous
ok "opencode 與 Hermes：載入 pipeline，經 es-mcp 查到 ES 的資料"

# 新增 pipeline 與資料集
host_sh 'mkdir -p elastic-mcp-config/skills/pipeline-extra
printf -- "---\nname: pipeline-extra\ndescription: 新增的測試 pipeline\n---\n內容\n" > elastic-mcp-config/skills/pipeline-extra/SKILL.md'
compose run --rm -T opencode debug skill 2>&1 | grep pipeline-extra >/dev/null || die "opencode 沒有讀到新的 pipeline"
deploy deploy-docker.yml
grep -q "Open WebUI：6 個工具、5 個 Skill" "$tmp/play.log" || die "Open WebUI 沒有匯入新的 pipeline"
[[ $(ids) == "$before" ]] || die "只新增 Skill 卻重建了容器"
host_sh 'sed -i "s/^keys:/  assets:\n    index: assets\nkeys:/" elastic-mcp-config/datasets.yaml'
fails_with "缺少 assets:read" deploy-docker.yml
[[ $(compose ps -q hermes) == "$(echo "$before" | tr ' ' '\n' | grep "$(compose ps -q hermes)")" ]] || die "Hermes 被重建"
[[ $before != *"$(compose ps -q es-mcp)"* ]] || die "datasets.yaml 變更後沒有重啟 es-mcp"
host_sh 'printf "datasets:\n  a: { index: \"*\" }\n" > /lab/bad.yaml; cp elastic-mcp-config/datasets.yaml /lab/keep.yaml; cp /lab/bad.yaml elastic-mcp-config/datasets.yaml'
fails_with "第 2 行，datasets.a.index" deploy-docker.yml
host_sh 'cp elastic-stack-mcp/examples/suricata/datasets.yaml elastic-mcp-config/datasets.yaml'
ok "新增 pipeline、新增資料集、datasets.yaml 有錯時在部署前停止"

# 改用 API key 與 client token，不驗證 ES 憑證
set_vars main.yml es_mcp_auth_token=true es_ca_file='""' es_username='""'
set_vars secrets.yml es_password='""' es_api_key="$(host cat /lab/out/api-key)" vllm_api_key=e2e-vllm-key
host_sh 'echo "# 使用者自己的修改" >> elastic-mcp/hermes/data/config.yaml'
deploy deploy-docker.yml
grep -q '通過（未驗證 ES 憑證）' "$tmp/play.log" || die "沒有標示未驗證 ES 憑證"
grep -q '沒有 token 時回 401' "$tmp/play.log" || die "沒有檢查 401"
host_sh 'grep -l "使用者自己的修改" elastic-mcp/hermes/data/config.yaml.*' >/dev/null || die "Hermes 的舊設定沒有備份"
host_sh 'stat -c "%a" elastic-mcp/secrets/token-* elastic-mcp/es-mcp/secrets/*' | sort -u | grep -x 600 >/dev/null || die "token 的權限"
[[ $(host_sh 'cut -d: -f1 elastic-mcp/es-mcp/secrets/tokens | tr "\n" " "') == "openwebui hermes opencode verify " ]] || die "tokens 的名稱"
tokens=$(host cat elastic-mcp/es-mcp/secrets/tokens)
analyse opencode opencode
analyse hermes hermes
[[ $(requests es_summarize_by_key) == *"Bearer e2e-vllm-key"* ]] || die "沒有送出模型服務的 API key"
deploy deploy-docker.yml
[[ $(changed) == 0 && $(host cat elastic-mcp/es-mcp/secrets/tokens) == "$tokens" ]] || die "重跑改變了 token 或設定：$(changed)"
ok "API key 與 client token：每個 client 用自己的 token，重跑不變"

compose down >/dev/null 2>&1; compose up -d >/dev/null 2>&1
verify() { # 直接執行 verify-offline.sh，預設用唯讀 API key
  host elastic-stack-mcp/scripts/verify-offline.sh --datasets /home/ops/elastic-mcp-config/datasets.yaml --es-url https://es.internal:9200 "$@"
}
key=(--api-key-file /lab/out/api-key)
verify "${key[@]}" --ca /lab/ca.crt --steps 3-7 --mcp-url http://127.0.0.1:8080 --mcp-token-file elastic-mcp/secrets/token-verify \
  --llm-url http://llm.internal:8000/v1 --llm-model qwen4 > "$tmp/verify.log" 2>&1 || { cat "$tmp/verify.log"; die "verify-offline.sh 3-7"; }
ok "docker compose down、up -d 後可用；verify-offline.sh 3-7（含 stdio）"
rejects() { # rejects <錯誤訊息> <verify 參數...>
  local text=$1 output; shift
  if output=$(verify "$@" 2>&1); then die "應該失敗「$text」：$*"; fi
  grep -qF -- "$text" <<< "$output" || die "應有「$text」，實際：$output"
}
host_sh 'echo wrong > /lab/wrong
printf "datasets:\n  gone: { index: \"gone-*\" }\n" > /lab/gone.yaml
printf "datasets:\n  alert: { index: \"alert-rollover-*\", time_field: src_ip }\n" > /lab/time.yaml'
rejects "FAIL [3]" "${key[@]}" --steps 3 --ca /lab/other.crt
rejects "HTTP 401" --es-user es-mcp-reader --es-password-file /lab/wrong --steps 3
rejects "FAIL [5]" "${key[@]}" --steps 5 --ca /lab/other.crt
rejects "多了 cluster:manage_own_api_key" --api-key-file /lab/out/wide-key --steps 4
rejects "缺少 gone-*:read" "${key[@]}" --steps 4 --datasets /lab/gone.yaml
rejects "time_field src_ip 的型別是 ip" "${key[@]}" --steps 4 --datasets /lab/time.yaml
rejects "第 2 行，datasets.a.index" "${key[@]}" --steps 4 --datasets /lab/bad.yaml
rejects "HTTP 401" "${key[@]}" --steps 6 --mcp-url http://127.0.0.1:8080
rejects "只能選一種" "${key[@]}" --es-user x --es-password-file /lab/wrong --steps 3
for case in "text 把工具呼叫寫成一般文字" "notool 沒有呼叫工具" "missing 缺少必填欄位" "short max_model_len"; do
  rejects "${case#* }" "${key[@]}" --llm-url "http://llm.internal:8000/${case%% *}" --llm-model qwen4 --steps 7
done
rejects "沒有模型 other" "${key[@]}" --llm-url http://llm.internal:8000 --llm-model other --steps 7
ok "verify-offline.sh 擋下 14 種錯誤設定"

compose exec -T es-mcp es-mcp init-dataset --name alert --index "alert-rollover-*" 2>/dev/null | host sh -c 'cat > /lab/draft.yaml'
verify "${key[@]}" --steps 4-5 --datasets /lab/draft.yaml >/dev/null || die "init-dataset 的草稿無法使用"

set_vars secrets.yml webui_admin_password=changed-in-the-ui
set_vars main.yml hermes_enabled=false opencode_enabled=false
deploy deploy-docker.yml
grep -q "手動匯入 Open WebUI 的 Skill" "$tmp/play.log" || die "管理員無法登入時沒有手動步驟"
[[ -z $(compose ps -aq hermes 2>/dev/null) ]] || die "停用 Hermes 後容器還在"
set_vars secrets.yml es_api_key=d3Jvbmc6a2V5
fails_with "FAIL [3]" deploy-docker.yml
ok "管理員密碼改過時給手動步驟；停用的 client 會移除；API key 錯誤時失敗並指出步驟"
