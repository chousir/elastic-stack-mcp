#!/usr/bin/env bash
# 在 airgap 主機驗證交付內容。任一項失敗即以非 0 結束。說明見 download.md。
#   scripts/verify-offline.sh --packages DIR --es-url URL --ca FILE --api-key-file FILE \
#     [--image es-mcp:dev] [--mcp-url URL --mcp-token-file FILE [--mcp-ca FILE]]
set -euo pipefail

usage() { sed -n '2,4p' "$0" | sed 's/^# \{0,1\}//' >&2; exit 2; }
packages="" es_url="" ca="" key_file="" image="es-mcp:dev" mcp_url="" mcp_token_file="" mcp_ca=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --packages) packages=${2:-} ;;
    --es-url) es_url=${2:-}; es_url=${es_url%/} ;;
    --ca) ca=${2:-} ;;
    --api-key-file) key_file=${2:-} ;;
    --image) image=${2:-} ;;
    --mcp-url) mcp_url=${2:-}; mcp_url=${mcp_url%/} ;;
    --mcp-token-file) mcp_token_file=${2:-} ;;
    --mcp-ca) mcp_ca=${2:-} ;;
    *) usage ;;
  esac
  shift 2 || usage
done
[[ -n $packages && -n $es_url && -n $ca && -n $key_file ]] || usage
[[ $es_url == https://* ]] || { echo "--es-url 必須是 https://" >&2; exit 2; }
packages=$(cd "$packages" && pwd) ca=$(realpath "$ca") key_file=$(realpath "$key_file")

step=0
pass() { echo "  ok: $*"; }
fail() { echo "FAIL [$step]: $*" >&2; exit 1; }
begin() { step=$((step + 1)); echo "[$step] $*"; }

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
umask 077
printf 'Authorization: ApiKey %s\n' "$(tr -d '[:space:]' < "$key_file")" > "$tmp/es-auth"

es() { # es <method> <path> [json body] → body in $tmp/out, prints HTTP status
  local args=(-sS -o "$tmp/out" -w '%{http_code}' --cacert "$ca" -H "@$tmp/es-auth" -X "$1" "$es_url$2")
  [[ $# -lt 3 ]] || args+=(-H 'Content-Type: application/json' --data-binary "$3")
  curl "${args[@]}"
}

begin "校驗碼（SHA256SUMS）"
(cd "$packages" && sha256sum -c --quiet SHA256SUMS) || fail "校驗碼不符：檔案在搬運中損毀或被修改，重新複製 packages/"
pass "$(wc -l < "$packages/SHA256SUMS") 個檔案"

begin "映像已載入（MANIFEST）"
grep -q $'^image\t' "$packages/MANIFEST" || fail "MANIFEST 沒有映像紀錄"
while IFS=$'\t' read -r _ file tag id _; do
  actual=$(docker image inspect -f '{{.Id}}' "$tag" 2>/dev/null) ||
    fail "$tag 未載入：docker load < $packages/$file"
  [[ $actual == "$id" ]] || fail "$tag 的 image id 是 $actual，MANIFEST 記錄 $id：重新 docker load < $packages/$file"
  pass "$tag"
done < <(grep $'^image\t' "$packages/MANIFEST")

begin "ES 認證與憑證驗證"
status=$(es GET /_security/_authenticate) || fail "連不上 $es_url（curl 錯誤見上）：確認位址、DNS、防火牆與 --ca"
[[ $status == 200 ]] || fail "_authenticate 回 HTTP $status：$(head -c 300 "$tmp/out")"
python3 -I -c 'import json,sys; d=json.load(open(sys.argv[1])); sys.exit(d.get("authentication_type")!="api_key")' "$tmp/out" ||
  fail "認證方式不是 API key"
pass "API key 認證成功"
rc=0; curl -sS -o /dev/null "$es_url/" 2>"$tmp/err" || rc=$?
[[ $rc -ne 0 ]] || fail "不帶 --cacert 也連得上：系統信任了這張 CA，或 ES 用的是公開 CA，無法證明 es-mcp 有驗證憑證"
grep -qiE 'certificate|SSL|TLS' "$tmp/err" || fail "不帶 CA 時的失敗不是 TLS 錯誤（curl $rc）：$(cat "$tmp/err")"
pass "不帶 CA 時 TLS 驗證失敗（curl $rc）"

begin "權限反向檢查（_has_privileges）"
allowed='["alert-rollover-*","http-rollover-*","mail-rollover-*","sip-rollover-*","ike-rollover-*"]'
others='[".kibana*",".security*",".async-search*","logs-*","metrics-*","*"]'
body='{"cluster":["monitor","manage","all"],"index":[
  {"names":'"$allowed"',"privileges":["read","view_index_metadata"]},
  {"names":'"$allowed"',"privileges":["write","index","create","create_doc","delete","manage","create_index","delete_index"]},
  {"names":'"$others"',"privileges":["read"]}]}'
status=$(es POST /_security/user/_has_privileges "$body") || fail "連線失敗"
[[ $status == 200 ]] || fail "_has_privileges 回 HTTP $status：$(head -c 300 "$tmp/out")"
python3 -I - "$tmp/out" <<'PY' || fail "權限不符（見上）：依 docs/real-env-adaptation.md 重建 API key"
import json, sys
d = json.load(open(sys.argv[1]))
bad = [f"cluster:{p}" for p, ok in d["cluster"].items() if ok]
for index, privs in d["index"].items():
    for priv, ok in privs.items():
        should = priv in ("read", "view_index_metadata") and index.endswith("-rollover-*")
        if ok != should:
            bad.append(f"{index}:{priv}={'有' if ok else '沒有'}")
for b in bad:
    print("  ", b, file=sys.stderr)
sys.exit(1 if bad else 0)
PY
pass "5 個 rollover 只有 read、view_index_metadata；其他索引無 read；無 cluster 權限"

mcp_check() { # mcp_check <reply file>: tools/list 有 5 個工具；get_field_catalog 有欄位
  python3 -I - "$@" <<'PY'
import json, sys
replies = {}
for line in open(sys.argv[1], encoding="utf-8"):
    line = line.strip()
    if line:
        msg = json.loads(line)
        if msg.get("jsonrpc") != "2.0":
            sys.exit(f"不是 JSON-RPC：{line[:200]}")
        replies[msg.get("id")] = msg
tools = sorted(t["name"] for t in replies[2]["result"]["tools"])
expected = ["correlate_by_flow", "get_field_catalog", "inspect_field_values", "pivot_entity_summary", "run_guarded_esql"]
if tools != expected:
    sys.exit(f"tools/list 是 {tools}")
if 3 in replies:
    result = replies[3]["result"]
    text = result["content"][0]["text"]
    if result.get("isError") or "| src_ip |" not in text:
        sys.exit(f"get_field_catalog 失敗：{text[:500]}")
PY
}

begin "stdio：docker run -i $image"
python3 -I - "$tmp/stdio.out" "$tmp/stdio.err" docker run -i --rm --network host \
  -v "$key_file:/run/secrets/es-api-key:ro" -e ES_API_KEY_FILE=/run/secrets/es-api-key \
  -v "$ca:/run/secrets/ca.crt:ro" -e ES_CA_CERT=/run/secrets/ca.crt \
  -e ES_URL="$es_url" -e ES_MCP_TRANSPORT=stdio -e ES_MCP_CLIENT_NAME=verify-offline \
  "$image" <<'PY' || fail "stdio 失敗；es-mcp 的 log：$(tail -n 5 "$tmp/stdio.err")"
import json, queue, subprocess, sys, threading
out_path, err_path, cmd = sys.argv[1], sys.argv[2], sys.argv[3:]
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
    call(3, "tools/call", {"name": "get_field_catalog", "arguments": {"protocol": "alert"}})
    p.stdin.close()
    out.close()
    p.wait(timeout=30)
PY
mcp_check "$tmp/stdio.out" || fail "stdio 回應不符"
grep -q '"target":"audit"' "$tmp/stdio.err" || fail "stderr 沒有稽核 log"
pass "initialize、tools/list（5 個工具）、get_field_catalog 有欄位；stdout 只有 JSON-RPC"

if [[ -n $mcp_url ]]; then
  begin "HTTP：$mcp_url"
  [[ -n $mcp_token_file ]] || fail "--mcp-url 需要 --mcp-token-file"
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

echo "全部通過"
