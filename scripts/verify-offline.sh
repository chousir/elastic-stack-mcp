#!/usr/bin/env bash
# 驗證交付內容與部署結果。任一項失敗即以非 0 結束。playbook 會自動執行；手動用法見 download.md。
#   scripts/verify-offline.sh [--steps 3,4,6-8] [--packages DIR] [--datasets FILE] \
#     [--es-url URL (--es-user NAME --es-password-file FILE | --api-key-file FILE) [--ca FILE]] [--image es-mcp:dev] \
#     [--mcp-url URL] [--mcp-token-file FILE] [--llm-url URL --llm-model NAME [--llm-key-file FILE]] \
#     [--compose-dir DIR] [--k8s-namespace NAME [--kubeconfig FILE]] [--clients webui,hermes,opencode --skills DIR [--webui-admin FILE]]
#   省略 --steps 時執行參數足夠的步驟：--packages 1-2、--es-url 3-4、--mcp-url 6、--llm-url 7、--clients 8。第 5 步（stdio）要指定。
set -euo pipefail

usage() { sed -n '2,8p' "$0" | sed 's/^# \{0,1\}//' >&2; exit 2; }
packages="" datasets="" es_url="" es_user="" es_password_file="" ca="" key_file="" image="es-mcp:dev" mcp_url="" mcp_token_file=""
llm_url="" llm_model="" llm_key_file="" compose_dir="" k8s_namespace="" kubeconfig="" clients="" skills="" webui_admin="" steps=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --steps) steps=${2:-} ;;
    --packages) packages=${2:-} ;;
    --datasets) datasets=${2:-} ;;
    --es-url) es_url=${2:-}; es_url=${es_url%/} ;;
    --es-user) es_user=${2:-} ;;
    --es-password-file) es_password_file=${2:-} ;;
    --ca) ca=${2:-} ;;
    --api-key-file) key_file=${2:-} ;;
    --image) image=${2:-} ;;
    --mcp-url) mcp_url=${2:-}; mcp_url=${mcp_url%/} ;;
    --mcp-token-file) mcp_token_file=${2:-} ;;
    --llm-url) llm_url=${2:-}; llm_url=${llm_url%/}; llm_url=${llm_url%/v1} ;;
    --llm-model) llm_model=${2:-} ;;
    --llm-key-file) llm_key_file=${2:-} ;;
    --compose-dir) compose_dir=${2:-} ;;
    --k8s-namespace) k8s_namespace=${2:-} ;;
    --kubeconfig) kubeconfig=${2:-} ;;
    --clients) clients=${2:-} ;;
    --skills) skills=${2:-} ;;
    --webui-admin) webui_admin=${2:-} ;;
    *) usage ;;
  esac
  shift 2 || usage
done

if [[ -z $steps ]]; then
  [[ -z $packages ]] || steps+=,1-2
  [[ -z $es_url ]] || steps+=,3-4
  [[ -z $mcp_url ]] || steps+=,6
  [[ -z $llm_url ]] || steps+=,7
  [[ -z $clients ]] || steps+=,8
  steps=${steps#,}
  [[ -n $steps ]] || usage
fi
declare -A run=()
IFS=, read -ra parts <<< "$steps"
for part in "${parts[@]}"; do
  [[ $part =~ ^([1-8])(-([1-8]))?$ ]] || { echo "--steps 格式錯誤：$steps" >&2; exit 2; }
  for ((i = BASH_REMATCH[1]; i <= ${BASH_REMATCH[3]:-${BASH_REMATCH[1]}}; i++)); do run[$i]=1; done
done
# 第 7 步使用 es-mcp 回傳的工具 schema
[[ -z ${run[7]:-} || -n ${run[5]:-}${run[6]:-} ]] || run[5]=1

uses_client() { [[ ,$clients, == *,$1,* ]]; }
need() { # need <步驟> <參數> <值>
  [[ -z ${run[$1]:-} || -n $3 ]] || { echo "第 $1 步需要 $2" >&2; exit 2; }
}
for i in 1 2; do need $i --packages "$packages"; done
[[ -z $key_file || -z $es_user$es_password_file ]] || { echo "--api-key-file 與 --es-user、--es-password-file 只能選一種" >&2; exit 2; }
[[ -n $es_user && -n $es_password_file || -z $es_user$es_password_file ]] || { echo "--es-user 與 --es-password-file 要一起使用" >&2; exit 2; }
es_auth=$key_file$es_password_file
for i in 3 5; do need $i --es-url "$es_url"; need $i "--es-password-file 或 --api-key-file" "$es_auth"; done
for i in 4 5 8; do need $i --datasets "$datasets"; done
if [[ -n $k8s_namespace ]]; then
  need 8 --skills "$skills"
else
  need 4 --es-url "$es_url"; need 4 "--es-password-file 或 --api-key-file" "$es_auth"
  need 6 "--mcp-url 或 --k8s-namespace" "$mcp_url"
fi
need 7 --llm-url "$llm_url"; need 7 --llm-model "$llm_model"
need 8 --clients "$clients"; need 8 --skills "$skills"
! uses_client webui || need 8 --webui-admin "$webui_admin"
if uses_client hermes || uses_client opencode; then need 8 --compose-dir "$compose_dir"; fi
[[ -z $es_url || $es_url == https://* ]] || { echo "--es-url 必須是 https://" >&2; exit 2; }
[[ -z $packages ]] || packages=$(cd "$packages" && pwd)
for path in datasets key_file es_password_file ca; do
  [[ -z ${!path} ]] || printf -v "$path" %s "$(realpath -e "${!path}")"
done
kube() { kubectl ${kubeconfig:+--kubeconfig "$kubeconfig"} -n "$k8s_namespace" "$@"; }
compose() { docker compose --project-directory "$compose_dir" "$@"; }

step=0
pass() { echo "  ok: $*"; }
fail() { echo "FAIL [$step]: $*" >&2; exit 1; }
begin() { step=$1; shift; echo "[$step] $*"; }
want() { [[ -n ${run[$1]:-} ]]; }

tmp=$(mktemp -d)
forward_pid=""
trap '[[ -z $forward_pid ]] || kill "$forward_pid" 2>/dev/null; rm -rf "$tmp"' EXIT
umask 077
[[ -z $key_file ]] || printf 'Authorization: ApiKey %s\n' "$(tr -d '[:space:]' < "$key_file")" > "$tmp/es-auth"
[[ -z $es_password_file ]] ||
  printf 'Authorization: Basic %s\n' "$(printf '%s:%s' "$es_user" "$(cat "$es_password_file")" | base64 -w 0)" > "$tmp/es-auth"
if [[ -n $ca ]]; then es_tls=(--cacert "$ca"); else es_tls=(--insecure); fi

es() { # es <method> <path> [json body] → body in $tmp/out, prints HTTP status
  local args=(-sS -o "$tmp/out" -w '%{http_code}' "${es_tls[@]}" -H "@$tmp/es-auth" -X "$1" "$es_url$2")
  [[ $# -lt 3 ]] || args+=(-H 'Content-Type: application/json' --data-binary "$3")
  curl "${args[@]}"
}

es_mcp() { # es_mcp <docker run 參數...> -- <es-mcp 參數...>：掛載 datasets.yaml，有 ES 認證時一併帶入
  local args=(-i --rm --user "$(id -u):$(id -g)" -v "$datasets:/etc/es-mcp/datasets.yaml:ro")
  while [[ $1 != -- ]]; do args+=("$1"); shift; done; shift
  [[ -z $ca ]] || args+=(-v "$ca:/run/secrets/ca.crt:ro" -e ES_CA_CERT=/run/secrets/ca.crt)
  [[ -z $key_file ]] || args+=(-v "$key_file:/run/secrets/es-api-key:ro" -e ES_API_KEY_FILE=/run/secrets/es-api-key)
  [[ -z $es_password_file ]] ||
    args+=(-v "$es_password_file:/run/secrets/es-password:ro" -e ES_PASSWORD_FILE=/run/secrets/es-password -e ES_USERNAME="$es_user")
  docker_cmd=(docker run "${args[@]}" -e ES_URL="$es_url" "$image" "$@")
}

deployed_es_mcp() { # 在部署好的 es-mcp 容器內執行子指令
  if [[ -n $k8s_namespace ]]; then
    kube exec -i deployment/es-mcp -- /usr/local/bin/es-mcp "$@"
  else
    compose exec -T es-mcp /usr/local/bin/es-mcp "$@"
  fi
}

if [[ -n $datasets ]]; then
  if [[ -n $k8s_namespace ]]; then
    deployed_es_mcp check-datasets --offline > "$tmp/datasets.json" 2> "$tmp/err" < /dev/null ||
      { echo "FAIL: 無法在 es-mcp 的 Pod 內執行檢查：$(cat "$tmp/err")" >&2; exit 1; }
  else
    es_mcp --network none -- check-datasets --offline
    "${docker_cmd[@]}" > "$tmp/datasets.json" 2> "$tmp/err" < /dev/null ||
      { echo "FAIL: $datasets 無效：$(grep -v '^{' "$tmp/err")" >&2; exit 1; }
  fi
fi

if want 1; then
  begin 1 "校驗碼（SHA256SUMS）"
  (cd "$packages" && sha256sum -c --quiet SHA256SUMS) || fail "校驗碼不符：檔案在搬運中損毀或被修改，重新複製 packages/"
  pass "$(wc -l < "$packages/SHA256SUMS") 個檔案"
fi

layers_id() { # 各層內容的雜湊；image id 會因 Docker 的儲存方式（overlay2、containerd）不同
  local layers; layers=$(docker image inspect -f '{{json .RootFS.Layers}}' "$1" 2>/dev/null) && sha256sum <<< "$layers" | cut -d' ' -f1
}

if want 2; then
  begin 2 "映像已載入（MANIFEST）"
  grep -q $'^image\t' "$packages/MANIFEST" || fail "MANIFEST 沒有映像紀錄"
  while IFS=$'\t' read -r _ file tag id _; do
    actual=$(layers_id "$tag") ||
      fail "$tag 未載入：docker load < $packages/$file"
    [[ $actual == "$id" ]] || fail "$tag 的內容與 MANIFEST 記錄的不同：重新 docker load < $packages/$file"
    pass "$tag"
  done < <(grep $'^image\t' "$packages/MANIFEST")
fi

if want 3; then
  begin 3 "ES 認證$([[ -n $ca ]] && echo 與憑證驗證 || echo "（未驗證 ES 憑證）")"
  status=$(es GET /_security/_authenticate) || fail "連不上 $es_url（curl 錯誤見上）：確認位址、DNS、防火牆${ca:+與 --ca}"
  [[ $status == 200 ]] || fail "_authenticate 回 HTTP $status（401：帳號、密碼或 API key 錯誤）：$(head -c 300 "$tmp/out")"
  if [[ -n $es_user ]]; then pass "以帳號 $es_user 認證成功"; else pass "API key 認證成功"; fi
  if [[ -n $ca ]]; then
    rc=0; curl -sS -o /dev/null "$es_url/" 2>"$tmp/err" || rc=$?
    [[ $rc -ne 0 ]] || fail "不帶 --cacert 也連得上：系統信任了這張 CA，或 ES 用的是公開 CA，無法證明 es-mcp 有驗證憑證"
    grep -qiE 'certificate|SSL|TLS' "$tmp/err" || fail "不帶 CA 時的失敗不是 TLS 錯誤（curl $rc）：$(cat "$tmp/err")"
    pass "不帶 CA 時 TLS 驗證失敗（curl $rc）"
  else
    pass "未驗證 ES 憑證（沒有 --ca）"
  fi
fi

if want 4; then
  begin 4 "權限與資料集（$datasets）"
  rc=0
  if [[ -n $k8s_namespace$compose_dir ]]; then
    deployed_es_mcp check-datasets 2> "$tmp/err" < /dev/null || rc=$?
  else
    es_mcp --network host -- check-datasets
    "${docker_cmd[@]}" 2> "$tmp/err" < /dev/null || rc=$?
  fi
  [[ $rc -eq 0 ]] ||
    fail "權限或資料集不符（見上）：role 依 docs/setup.md 第 2 步修改，資料集依 docs/real-env-adaptation.md 修正。$(grep -v '^{' "$tmp/err" || true)"
fi

mcp_check() { # mcp_check <reply file>：工具清單與 datasets.yaml 相符；get_field_catalog 有欄位
  python3 -I - "$1" "$tmp/datasets.json" <<'PY'
import json, os, sys
replies = {}
for line in open(sys.argv[1], encoding="utf-8"):
    line = line.strip()
    if line:
        msg = json.loads(line)
        if msg.get("jsonrpc") != "2.0":
            sys.exit(f"不是 JSON-RPC：{line[:200]}")
        replies[msg.get("id")] = msg
tools = sorted(t["name"] for t in replies[2]["result"]["tools"])
base = {"get_field_catalog", "inspect_field_values", "list_datasets", "run_guarded_esql"}
if not base <= set(tools):
    sys.exit(f"tools/list 是 {tools}")
if os.path.exists(sys.argv[2]):
    expected = json.load(open(sys.argv[2]))["tools"]
    if tools != expected:
        sys.exit(f"tools/list 是 {tools}，datasets.yaml 應為 {expected}")
if 3 in replies:
    result = replies[3]["result"]
    text = result["content"][0]["text"]
    if result.get("isError") or "| ✓ |" not in text:
        sys.exit(f"get_field_catalog 失敗：{text[:500]}")
PY
}

if want 5; then
  begin 5 "stdio：docker run -i $image"
  es_mcp --network host -e ES_MCP_TRANSPORT=stdio -e ES_MCP_CLIENT_NAME=verify-offline --
  python3 -I - "$tmp/stdio.out" "$tmp/stdio.err" "$tmp/datasets.json" "${docker_cmd[@]}" <<'PY' || fail "stdio 失敗；es-mcp 的 log：$(tail -n 5 "$tmp/stdio.err")"
import json, queue, subprocess, sys, threading
out_path, err_path, cmd = sys.argv[1], sys.argv[2], sys.argv[4:]
dataset = next(iter(json.load(open(sys.argv[3]))["datasets"]))
with open(err_path, "w") as err:
    p = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=err, text=True)
    lines = queue.Queue()
    threading.Thread(target=lambda: [lines.put(l) for l in p.stdout] + [lines.put(None)], daemon=True).start()
    out = open(out_path, "w")
    def call(id, method, params):
        p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": id, "method": method, "params": params}) + "\n")
        p.stdin.flush()
        while True:
            line = lines.get(timeout=60)
            if line is None:
                sys.exit("es-mcp 已結束")
            out.write(line)
            if json.loads(line).get("id") == id:
                return
    call(1, "initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "verify-offline", "version": "1"}})
    p.stdin.write(json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}) + "\n")
    call(2, "tools/list", {})
    call(3, "tools/call", {"name": "get_field_catalog", "arguments": {"dataset": dataset}})
    p.stdin.close()
    out.close()
    p.wait(timeout=30)
PY
  mcp_check "$tmp/stdio.out" || fail "stdio 回應不符"
  grep -q '"target":"audit"' "$tmp/stdio.err" || fail "stderr 沒有稽核 log"
  pass "initialize、tools/list、get_field_catalog 有欄位；stdout 只有 JSON-RPC"
fi

if want 6; then
  if [[ -n $k8s_namespace ]]; then
    kube port-forward --address 127.0.0.1 deployment/es-mcp :8080 > "$tmp/forward" 2>&1 &
    forward_pid=$!
    for _ in $(seq 50); do grep -q 'Forwarding from' "$tmp/forward" && break; sleep 0.2; done
    port=$(sed -n 's/^Forwarding from 127.0.0.1:\([0-9]*\).*/\1/p' "$tmp/forward")
    [[ -n $port ]] || { step=6; fail "kubectl port-forward 失敗：$(cat "$tmp/forward")"; }
    mcp_url="http://127.0.0.1:$port"
  fi
  begin 6 "HTTP：$mcp_url${mcp_token_file:+（Bearer token）}"
  base=${mcp_url%/mcp}
  health=$(curl -sS --retry 15 --retry-delay 1 --retry-all-errors "$base/healthz") || fail "連不上 $base"
  [[ $health == ok ]] || fail "$base/healthz 不是 ok"
  list_tools() { # list_tools [curl 參數...] → HTTP status
    curl -sS -o "$tmp/http.out" -w '%{http_code}' "$@" -H 'Content-Type: application/json' -H 'Accept: application/json, text/event-stream' \
      --data-binary '{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}' "$base/mcp"
  }
  mcp_auth=()
  if [[ -n $mcp_token_file ]]; then
    status=$(list_tools) || fail "連線失敗"
    [[ $status == 401 ]] || fail "沒有 token 的請求回 HTTP $status，應為 401：es-mcp 沒有啟用 client 認證"
    printf 'Authorization: Bearer %s\n' "$(tr -d '[:space:]' < "$mcp_token_file")" > "$tmp/mcp-auth"
    mcp_auth=(-H "@$tmp/mcp-auth")
  fi
  status=$(list_tools "${mcp_auth[@]}") || fail "連線失敗"
  [[ $status == 200 ]] || fail "tools/list 回 HTTP $status（401：token 錯誤；403：Host 不在 ES_MCP_ALLOWED_HOSTS）"
  mcp_check "$tmp/http.out" || fail "HTTP tools/list 回應不符"
  pass "/healthz 與 tools/list$([[ -n $mcp_token_file ]] && echo '，沒有 token 時回 401' || echo '（沒有 client 認證）')"
fi

if want 7; then
  begin 7 "模型：$llm_model（$llm_url）"
  llm_from=()
  if uses_client webui && [[ -n $k8s_namespace ]]; then
    llm_from=(kube exec -i deployment/open-webui --)
  elif uses_client webui && [[ -n $compose_dir ]]; then
    llm_from=(compose exec -T open-webui)
  fi
  llm() { # llm <秒數> <path> <輸出檔> [body 檔]：有部署 Open WebUI 時從它的容器連線。參數從 stdin 傳入，key 不出現在命令列
    python3 -I - "$llm_url$2" "$llm_key_file" "${4:-}" > "$tmp/llm.curl" <<'PY'
import json, pathlib, sys
url, key, body = sys.argv[1:]
print("url =", json.dumps(url))
if key:
    print("header =", json.dumps("Authorization: Bearer " + pathlib.Path(key).read_text().strip()))
if body:
    print('header = "Content-Type: application/json"')
    print("data-binary =", json.dumps(pathlib.Path(body).read_text().strip()))
PY
    "${llm_from[@]}" curl -sS --max-time "$1" -w '\n%{http_code}' -K - < "$tmp/llm.curl" > "$tmp/llm.out" || return
    status=$(tail -n 1 "$tmp/llm.out")
    sed '$d' "$tmp/llm.out" > "$3"
  }
  llm 30 /v1/models "$tmp/models" || fail "連不上 $llm_url（curl 錯誤見上）${llm_from:+，從 Open WebUI 的容器內連線}"
  [[ $status == 200 ]] || fail "/v1/models 回 HTTP $status（401：需要 vLLM 的 API key）：$(head -c 300 "$tmp/models")"
  python3 -I - "$tmp/models" "$llm_model" <<'PY' || fail "模型清單不符（見上）"
import json, sys
models = {m["id"]: m for m in json.load(open(sys.argv[1], encoding="utf-8"))["data"]}
model = models.get(sys.argv[2])
if not model:
    sys.exit(f"沒有模型 {sys.argv[2]}，服務提供的是 {sorted(models)}：檢查 vLLM 的 --served-model-name")
length = model.get("max_model_len") or 0
if length < 65536:
    sys.exit(f"max_model_len 是 {length}，至少要 65536：檢查 vLLM 的 --max-model-len")
PY
  pass "/v1/models 有 $llm_model，max_model_len ≥ 65536"

  tools_reply="$tmp/stdio.out"; [[ -s $tools_reply ]] || tools_reply="$tmp/http.out"
  # tool_choice 用 auto：指定工具時 vLLM 走限制解碼，測不到 parser
  python3 -I - "$tools_reply" "$llm_model" > "$tmp/chat.json" <<'PY'
import json, sys
for line in open(sys.argv[1], encoding="utf-8"):
    if line.strip() and (msg := json.loads(line)).get("id") == 2:
        tools = msg["result"]["tools"]
dataset = next(t for t in tools if t["name"] == "get_field_catalog")["inputSchema"]["properties"]["dataset"]["enum"][0]
print(json.dumps({
    "model": sys.argv[2], "temperature": 0, "max_tokens": 4096, "tool_choice": "auto",
    "messages": [{"role": "user", "content": f"請呼叫 get_field_catalog 工具，列出 dataset 為 {dataset} 的欄位。直接呼叫工具，不要用文字回答。"}],
    "tools": [{"type": "function", "function": {
        "name": t["name"], "description": t.get("description", ""), "parameters": t["inputSchema"]}} for t in tools],
}))
PY
  llm 300 /v1/chat/completions "$tmp/chat.out" "$tmp/chat.json" || fail "/v1/chat/completions 連線失敗或超過 300 秒"
  [[ $status == 200 ]] ||
    fail "/v1/chat/completions 回 HTTP $status（訊息提到 tool choice 時，vLLM 缺少 --enable-auto-tool-choice 或 --tool-call-parser）：$(head -c 500 "$tmp/chat.out")"
  python3 -I - "$tmp/chat.out" "$tmp/chat.json" <<'PY' || fail "工具呼叫不符（見上）"
import json, re, sys
choice = json.load(open(sys.argv[1], encoding="utf-8"))["choices"][0]
tools = {t["function"]["name"]: t["function"]["parameters"] for t in json.load(open(sys.argv[2], encoding="utf-8"))["tools"]}
message = choice["message"]
calls = message.get("tool_calls") or []
if not calls:
    content = message.get("content") or ""
    reasoning = message.get("reasoning") or message.get("reasoning_content") or ""
    markup = r"<tool_call|<function|<\|tool"
    if "get_field_catalog" in content or re.search(markup, content + reasoning):
        sys.exit("模型把工具呼叫寫成一般文字，沒有 tool_calls：vLLM 的 --tool-call-parser（或 --reasoning-parser）"
                 f"與模型不符。內容：{(content or reasoning)[:300]}")
    sys.exit(f"模型沒有呼叫工具（finish_reason={choice.get('finish_reason')}）：{(content or reasoning)[:300]}")
call = calls[0]["function"]
if call["name"] != "get_field_catalog":
    sys.exit(f"模型呼叫的是 {call['name']}，應為 get_field_catalog")
try:
    arguments = json.loads(call["arguments"])
except ValueError as e:
    sys.exit(f"arguments 不是合法 JSON（{e}）：{call['arguments'][:300]}")
if not isinstance(arguments, dict):
    sys.exit(f"arguments 不是 JSON object：{call['arguments'][:300]}")
missing = [f for f in tools["get_field_catalog"].get("required", []) if f not in arguments]
if missing:
    sys.exit(f"arguments 缺少必填欄位 {missing}：{call['arguments'][:300]}")
PY
  pass "模型以 tool_calls 呼叫 get_field_catalog，參數符合 schema"
fi

if want 8; then
  begin 8 "client：$clients"
  mapfile -t skill_names < <(cd "$skills" && for f in */SKILL.md; do echo "${f%/SKILL.md}"; done)
  expected=$(python3 -I -c 'import json,sys; print(",".join(json.load(open(sys.argv[1]))["tools"]))' "$tmp/datasets.json")
  has_all() { # has_all <client> <輸出檔> <逗號分隔的名稱>
    local name missing=() names
    IFS=, read -ra names <<< "$3"
    for name in "${names[@]}"; do grep -qF -- "$name" "$2" || missing+=("$name"); done
    [[ ${#missing[@]} -eq 0 ]] || fail "$1 缺少：${missing[*]}。輸出：$(tail -n 20 "$2")"
  }
  skill_list=$(IFS=,; echo "${skill_names[*]}")
  if uses_client opencode; then
    compose run --rm -T opencode mcp list < /dev/null > "$tmp/client" 2>&1 || fail "opencode 無法執行：$(tail -n 20 "$tmp/client")"
    grep -q connected "$tmp/client" || fail "opencode 連不上 es-mcp：$(tail -n 20 "$tmp/client")"
    compose run --rm -T opencode debug skill < /dev/null > "$tmp/client" 2>&1 || fail "opencode 無法列出 Skill：$(tail -n 20 "$tmp/client")"
    has_all opencode "$tmp/client" "$skill_list"
    pass "opencode：es-mcp 已連線，${#skill_names[@]} 個 Skill"
  fi
  if uses_client hermes; then
    for _ in $(seq 60); do
      rc=0; compose exec -T hermes hermes mcp test es < /dev/null > "$tmp/client" 2>&1 || rc=$?
      [[ $rc -ne 0 ]] || ! grep -qF list_datasets "$tmp/client" || break
      sleep 2
    done
    [[ $rc -eq 0 ]] || fail "Hermes 連不上 es-mcp：$(tail -n 20 "$tmp/client")"
    has_all "Hermes 的 es-mcp 工具" "$tmp/client" "$expected"
    compose exec -T -e COLUMNS=250 hermes hermes skills list < /dev/null > "$tmp/client" 2>&1 || fail "Hermes 無法列出 Skill：$(tail -n 20 "$tmp/client")"
    has_all "Hermes 的 Skill" "$tmp/client" "$skill_list"
    pass "Hermes：$(tr , '\n' <<< "$expected" | wc -l) 個工具，${#skill_names[@]} 個 Skill"
  fi
  if uses_client webui; then
    if [[ -n $k8s_namespace ]]; then
      webui_exec=(kubectl ${kubeconfig:+--kubeconfig "$kubeconfig"} -n "$k8s_namespace" exec -i deployment/open-webui --)
    else
      webui_exec=(docker compose --project-directory "$compose_dir" exec -T open-webui)
    fi
    rc=0
    python3 -I "$(dirname "$0")/../ansible/roles/webui/files/webui.py" check --admin "$webui_admin" --skills "$skills" --tools "$expected" \
      -- "${webui_exec[@]}" > "$tmp/client" 2>&1 || rc=$?
    case $rc in
      0) pass "$(cat "$tmp/client")" ;;
      3) echo "  略過: $(cat "$tmp/client")。把網頁上的新密碼填入 secrets.yml 後重跑，才能檢查 Open WebUI" ;;
      *) fail "$(cat "$tmp/client")" ;;
    esac
  fi
fi

if [[ -z $ca && -n $es_url && -n ${run[3]:-}${run[4]:-}${run[5]:-} ]]; then
  echo "通過（未驗證 ES 憑證）：第 $(printf '%s\n' "${!run[@]}" | sort | paste -sd,) 步"
else
  echo "通過：第 $(printf '%s\n' "${!run[@]}" | sort | paste -sd,) 步"
fi
