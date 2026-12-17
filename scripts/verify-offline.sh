#!/usr/bin/env bash
# 在 airgap 主機驗證交付內容。任一項失敗即以非 0 結束。說明見 download.md。
#   scripts/verify-offline.sh [--steps 1-5] --packages DIR --datasets FILE --es-url URL --api-key-file FILE \
#     [--ca FILE] [--image es-mcp:dev] [--mcp-url URL --mcp-token-file FILE [--mcp-ca FILE]] \
#     [--llm-url URL --llm-model NAME [--llm-key-file FILE]]
#   --steps 例如 1-2 或 3,4；省略時執行 1-5，有 --mcp-url 加 6，有 --llm-url 加 7。
set -euo pipefail

usage() { sed -n '2,6p' "$0" | sed 's/^# \{0,1\}//' >&2; exit 2; }
packages="" datasets="" es_url="" ca="" key_file="" image="es-mcp:dev" mcp_url="" mcp_token_file="" mcp_ca=""
llm_url="" llm_model="" llm_key_file="" steps=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --steps) steps=${2:-} ;;
    --packages) packages=${2:-} ;;
    --datasets) datasets=${2:-} ;;
    --es-url) es_url=${2:-}; es_url=${es_url%/} ;;
    --ca) ca=${2:-} ;;
    --api-key-file) key_file=${2:-} ;;
    --image) image=${2:-} ;;
    --mcp-url) mcp_url=${2:-}; mcp_url=${mcp_url%/} ;;
    --mcp-token-file) mcp_token_file=${2:-} ;;
    --mcp-ca) mcp_ca=${2:-} ;;
    --llm-url) llm_url=${2:-}; llm_url=${llm_url%/}; llm_url=${llm_url%/v1} ;;
    --llm-model) llm_model=${2:-} ;;
    --llm-key-file) llm_key_file=${2:-} ;;
    *) usage ;;
  esac
  shift 2 || usage
done

if [[ -z $steps ]]; then
  steps=1-5
  [[ -z $mcp_url ]] || steps+=,6
  [[ -z $llm_url ]] || steps+=,7
fi
declare -A run=()
IFS=, read -ra parts <<< "$steps"
for part in "${parts[@]}"; do
  [[ $part =~ ^([1-7])(-([1-7]))?$ ]] || { echo "--steps 格式錯誤：$steps" >&2; exit 2; }
  for ((i = BASH_REMATCH[1]; i <= ${BASH_REMATCH[3]:-${BASH_REMATCH[1]}}; i++)); do run[$i]=1; done
done
# 第 7 步使用 es-mcp 回傳的工具 schema
[[ -z ${run[7]:-} || -n ${run[5]:-}${run[6]:-} ]] || run[5]=1

need() { # need <步驟> <參數> <值>
  [[ -z ${run[$1]:-} || -n $3 ]] || { echo "第 $1 步需要 $2" >&2; exit 2; }
}
for i in 1 2; do need $i --packages "$packages"; done
for i in 3 4 5; do need $i --es-url "$es_url"; need $i --api-key-file "$key_file"; done
for i in 4 5; do need $i --datasets "$datasets"; done
need 6 --mcp-url "$mcp_url"; need 6 --mcp-token-file "$mcp_token_file"
need 7 --llm-url "$llm_url"; need 7 --llm-model "$llm_model"
[[ -z $es_url || $es_url == https://* ]] || { echo "--es-url 必須是 https://" >&2; exit 2; }
[[ -z $packages ]] || packages=$(cd "$packages" && pwd)
[[ -z $datasets ]] || datasets=$(realpath -e "$datasets")
[[ -z $key_file ]] || key_file=$(realpath -e "$key_file")
[[ -z $ca ]] || ca=$(realpath -e "$ca")

step=0
pass() { echo "  ok: $*"; }
fail() { echo "FAIL [$step]: $*" >&2; exit 1; }
begin() { step=$1; shift; echo "[$step] $*"; }
want() { [[ -n ${run[$1]:-} ]]; }

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
umask 077
[[ -z $key_file ]] || printf 'Authorization: ApiKey %s\n' "$(tr -d '[:space:]' < "$key_file")" > "$tmp/es-auth"
if [[ -n $ca ]]; then es_tls=(--cacert "$ca"); else es_tls=(--insecure); fi

es() { # es <method> <path> [json body] → body in $tmp/out, prints HTTP status
  local args=(-sS -o "$tmp/out" -w '%{http_code}' "${es_tls[@]}" -H "@$tmp/es-auth" -X "$1" "$es_url$2")
  [[ $# -lt 3 ]] || args+=(-H 'Content-Type: application/json' --data-binary "$3")
  curl "${args[@]}"
}

es_mcp() { # es_mcp <docker run 參數...> -- <es-mcp 參數...>：掛載 datasets.yaml，有 ES 認證時一併帶入
  local args=(-i --rm -v "$datasets:/etc/es-mcp/datasets.yaml:ro")
  while [[ $1 != -- ]]; do args+=("$1"); shift; done; shift
  [[ -z $ca ]] || args+=(-v "$ca:/run/secrets/ca.crt:ro" -e ES_CA_CERT=/run/secrets/ca.crt)
  [[ -z $key_file ]] || args+=(-v "$key_file:/run/secrets/es-api-key:ro" -e ES_API_KEY_FILE=/run/secrets/es-api-key)
  docker_cmd=(docker run "${args[@]}" -e ES_URL="$es_url" "$image" "$@")
}

if [[ -n $datasets ]]; then
  es_mcp --network none -- check-datasets --offline
  "${docker_cmd[@]}" > "$tmp/datasets.json" 2> "$tmp/err" < /dev/null ||
    { echo "FAIL: $datasets 無效：$(grep -v '^{' "$tmp/err")" >&2; exit 1; }
fi

if want 1; then
  begin 1 "校驗碼（SHA256SUMS）"
  (cd "$packages" && sha256sum -c --quiet SHA256SUMS) || fail "校驗碼不符：檔案在搬運中損毀或被修改，重新複製 packages/"
  pass "$(wc -l < "$packages/SHA256SUMS") 個檔案"
fi

if want 2; then
  begin 2 "映像已載入（MANIFEST）"
  grep -q $'^image\t' "$packages/MANIFEST" || fail "MANIFEST 沒有映像紀錄"
  while IFS=$'\t' read -r _ file tag id _; do
    actual=$(docker image inspect -f '{{.Id}}' "$tag" 2>/dev/null) ||
      fail "$tag 未載入：docker load < $packages/$file"
    [[ $actual == "$id" ]] || fail "$tag 的 image id 是 $actual，MANIFEST 記錄 $id：重新 docker load < $packages/$file"
    pass "$tag"
  done < <(grep $'^image\t' "$packages/MANIFEST")
fi

if want 3; then
  begin 3 "ES 認證$([[ -n $ca ]] && echo 與憑證驗證 || echo "（未驗證 ES 憑證）")"
  status=$(es GET /_security/_authenticate) || fail "連不上 $es_url（curl 錯誤見上）：確認位址、DNS、防火牆${ca:+與 --ca}"
  [[ $status == 200 ]] || fail "_authenticate 回 HTTP $status：$(head -c 300 "$tmp/out")"
  python3 -I -c 'import json,sys; d=json.load(open(sys.argv[1])); sys.exit(d.get("authentication_type")!="api_key")' "$tmp/out" ||
    fail "認證方式不是 API key"
  pass "API key 認證成功"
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
  body=$(python3 -I - "$tmp/datasets.json" <<'PY'
import json, sys
allowed = [d["index"] for d in json.load(open(sys.argv[1]))["datasets"].values()]
others = [o for o in (".kibana*", ".security*", ".async-search*", "logs-*", "metrics-*", "*") if o not in allowed]
print(json.dumps({
    "cluster": ["monitor", "manage", "manage_security", "manage_api_key", "manage_own_api_key", "all"],
    "index": [
        {"names": allowed, "privileges": ["read", "view_index_metadata"]},
        {"names": allowed, "privileges": ["write", "index", "create", "create_doc", "delete", "manage", "create_index", "delete_index"]},
        {"names": others, "privileges": ["read"]}]}))
PY
)
  status=$(es POST /_security/user/_has_privileges "$body") || fail "連線失敗"
  [[ $status == 200 ]] || fail "_has_privileges 回 HTTP $status：$(head -c 300 "$tmp/out")"
  python3 -I - "$tmp/out" "$tmp/datasets.json" <<'PY' || fail "權限不符（見上）：依 docs/setup.md 重建 API key（建立時要帶 role_descriptors，索引與 datasets.yaml 相同）"
import json, sys
d = json.load(open(sys.argv[1]))
allowed = {x["index"] for x in json.load(open(sys.argv[2]))["datasets"].values()}
bad = [f"cluster:{p}" for p, ok in d["cluster"].items() if ok]
for index, privs in d["index"].items():
    for priv, ok in privs.items():
        should = priv in ("read", "view_index_metadata") and index in allowed
        if ok != should:
            bad.append(f"{index}:{priv}={'有' if ok else '沒有'}")
for b in bad:
    print("  ", b, file=sys.stderr)
sys.exit(1 if bad else 0)
PY
  pass "datasets.yaml 的索引只有 read、view_index_metadata；其他索引無 read；無 cluster 權限"
  es_mcp --network host -- check-datasets
  "${docker_cmd[@]}" 2> "$tmp/err" < /dev/null ||
    fail "資料集與 ES 不符（見上）：依 docs/real-env-adaptation.md 修正 datasets.yaml。$(grep -v '^{' "$tmp/err" || true)"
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
  begin 6 "HTTP：$mcp_url"
  base=${mcp_url%/mcp}
  tls=(); [[ -z $mcp_ca ]] || tls=(--cacert "$mcp_ca")
  [[ $(curl -sS "${tls[@]}" "$base/healthz") == ok ]] || fail "$base/healthz 不是 ok"
  printf 'Authorization: Bearer %s\n' "$(tr -d '[:space:]' < "$mcp_token_file")" > "$tmp/mcp-auth"
  status=$(curl -sS "${tls[@]}" -o "$tmp/http.out" -w '%{http_code}' -H "@$tmp/mcp-auth" \
    -H 'Content-Type: application/json' -H 'Accept: application/json, text/event-stream' \
    --data-binary '{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}' "$base/mcp") || fail "連線失敗"
  [[ $status == 200 ]] || fail "tools/list 回 HTTP $status（401：token 錯誤；403：Host 不在 ES_MCP_ALLOWED_HOSTS）"
  mcp_check "$tmp/http.out" || fail "HTTP tools/list 回應不符"
  pass "/healthz 與 Bearer tools/list"
fi

if want 7; then
  begin 7 "模型：$llm_model（$llm_url）"
  llm_auth=()
  if [[ -n $llm_key_file ]]; then
    printf 'Authorization: Bearer %s\n' "$(tr -d '[:space:]' < "$llm_key_file")" > "$tmp/llm-auth"
    llm_auth=(-H "@$tmp/llm-auth")
  fi
  status=$(curl -sS --max-time 30 "${llm_auth[@]}" -o "$tmp/models" -w '%{http_code}' "$llm_url/v1/models") ||
    fail "連不上 $llm_url（curl 錯誤見上）"
  [[ $status == 200 ]] || fail "/v1/models 回 HTTP $status（401：需要 --llm-key-file）：$(head -c 300 "$tmp/models")"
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
  status=$(curl -sS --max-time 300 "${llm_auth[@]}" -o "$tmp/chat.out" -w '%{http_code}' \
    -H 'Content-Type: application/json' --data-binary "@$tmp/chat.json" "$llm_url/v1/chat/completions") ||
    fail "/v1/chat/completions 連線失敗或超過 300 秒"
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

if [[ -z $ca && -n ${run[3]:-}${run[4]:-}${run[5]:-} ]]; then
  echo "通過（未驗證 ES 憑證）：第 $(printf '%s\n' "${!run[@]}" | sort | paste -sd,) 步"
else
  echo "通過：第 $(printf '%s\n' "${!run[@]}" | sort | paste -sd,) 步"
fi
