#!/usr/bin/env bash
# opencode and Hermes drive es-mcp without internet access, using the files and
# commands from docs/setup.md, a fake model and a TLS Elasticsearch 9.4.2.
# Also exercises scripts/verify-offline.sh, including the failures it must report.
set -euo pipefail
cd "$(dirname "$0")/.."
REPO=$(cd .. && pwd)
export ES_MCP_DATASETS="$REPO/examples/suricata/datasets.yaml" PIPELINE_DIR="$REPO/examples/suricata/skills"
export E2E_DIR="$PWD/e2e-clients" ELASTIC_PASSWORD=e2e-elastic-password
es_image=docker.elastic.co/elasticsearch/elasticsearch:9.4.2
llm_image=nousresearch/hermes-agent:v1.0.1

scripts/dev.sh image >/dev/null 2>&1 || { echo "image build failed: run scripts/dev.sh image" >&2; exit 1; }

tmp=$(mktemp -d)
project="es-mcp-e2e-clients"
export E2E_CERTS="$tmp/certs" ES_MCP_SECRETS_DIR="$tmp/secrets" OPENCODE_DIR="$tmp/opencode" HERMES_DIR="$tmp/hermes"
HERMES_UID=$(id -u) HERMES_GID=$(id -g)
export HERMES_UID HERMES_GID
compose() {
  OPENCODE_ES_MCP_TOKEN=$(sed -n 's/^opencode://p' "$ES_MCP_SECRETS_DIR/tokens" 2>/dev/null) docker compose -p "$project" \
    -f docker/compose.yaml ${ES_CA:+-f docker/compose.ca.yaml} -f e2e-clients/compose.yaml "$@"
}
cleanup() {
  ES_URL=- compose --profile '*' down -v --remove-orphans >/dev/null 2>&1 || true
  # the containers leave files owned by other users
  docker run --rm --network none -u 0 -v "$tmp:/t" --entrypoint sh "$llm_image" -c 'rm -rf /t/*' >/dev/null 2>&1 || true
  rm -rf "$tmp"
}
trap cleanup EXIT

ok() { echo "✓ $*"; }
die() { echo "FAIL: $*" >&2; exit 1; }
# the bash block of a step in docs/setup.md
documented() {
  python3 -I - "$REPO/docs/setup.md" "$1" <<'PY'
import pathlib, re, sys
section = re.search(rf"^### {sys.argv[2]}\. .*?(?=^##|\Z)", pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"), re.M | re.S).group(0)
print(re.search(r"```bash\n(.*?)```", section, re.S).group(1))
PY
}

mkdir -p "$E2E_CERTS" "$ES_MCP_SECRETS_DIR" "$OPENCODE_DIR" "$tmp/packages"
install -d -m 0700 "$HERMES_DIR"
docker run --rm --network none -u 0 -v "$E2E_CERTS:/c" --entrypoint bash "$es_image" -ec '
  cd /c
  for ca in ca other; do elasticsearch-certutil ca --silent --pem --out /c/$ca.zip; unzip -q $ca.zip -d x && mv x/ca $ca && rm -r x $ca.zip; done
  elasticsearch-certutil cert --silent --pem --name es --dns localhost,elasticsearch --ca-cert /c/ca/ca.crt --ca-key /c/ca/ca.key --out /c/es.zip
  unzip -q es.zip && rm es.zip && chmod -R a+rX .'

export ES_URL=https://elasticsearch:9200
compose up -d --wait elasticsearch llm >/dev/null 2>&1 || { compose logs --tail 30; die "services did not start"; }
es="https://$(compose port elasticsearch 9200 | sed 's/127.0.0.1/localhost/')"
llm="http://$(compose port llm 8000)"
ca="$E2E_CERTS/ca/ca.crt"
python3 -I e2e-clients/setup_api.py "$REPO/docs/setup.md" "$es" "$ca" "$ELASTIC_PASSWORD" "$ES_MCP_SECRETS_DIR"
for _ in 1 2; do bash -euc "$(documented B3)"; done
[[ $(wc -l < "$ES_MCP_SECRETS_DIR/tokens") == 3 ]] || die "B3 is not repeatable"
ok "docs/setup.md B1–B3"

cp "$ca" "$ES_MCP_SECRETS_DIR/ca.crt"
ES_MCP_PORT=$(python3 -I -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
export ES_MCP_PORT
ES_CA=$ca compose up -d es-mcp >/dev/null 2>&1
printf 'image\t-\tes-mcp:dev\t%s\t-\n' "$(docker image inspect -f '{{.Id}}' es-mcp:dev)" > "$tmp/packages/MANIFEST"
(cd "$tmp/packages" && sha256sum MANIFEST > SHA256SUMS)
sed -n 's/^opencode://p' "$ES_MCP_SECRETS_DIR/tokens" > "$tmp/token"

verify() { "$REPO/scripts/verify-offline.sh" --datasets "$ES_MCP_DATASETS" --es-url "$es" --api-key-file "$ES_MCP_SECRETS_DIR/es-api-key" "$@"; }
rejects() { # rejects <text in the error> <verify args...>
  local text=$1 output; shift
  if output=$(verify "$@" 2>&1); then die "should fail with '$text': $*"; fi
  grep -qF -- "$text" <<< "$output" || die "expected '$text', got: $output"
  ok "verify-offline.sh rejects: $text"
}
for _ in $(seq 30); do curl -sf "http://127.0.0.1:$ES_MCP_PORT/healthz" >/dev/null && break; sleep 1; done
verify --packages "$tmp/packages" --ca "$ca" --mcp-url "http://127.0.0.1:$ES_MCP_PORT" --mcp-token-file "$tmp/token" \
  --llm-url "$llm/v1" --llm-model qwen4
output=$(verify --steps 3-5)
grep -q '通過（未驗證 ES 憑證）' <<< "$output" || die "missing the unverified note: $output"
ok "verify-offline.sh steps 1-7 with --ca, 3-5 without"
rejects "FAIL [3]" --steps 3 --ca "$E2E_CERTS/other/ca.crt"
rejects "FAIL [5]" --steps 5 --ca "$E2E_CERTS/other/ca.crt"
rejects "cluster:manage_own_api_key" --steps 4 --ca "$ca" --api-key-file "$ES_MCP_SECRETS_DIR/wide-key"
printf 'datasets:\n  gone: { index: "gone-*" }\n' > "$tmp/gone.yaml"
printf 'datasets:\n  alert: { index: "alert-rollover-*", time_field: src_ip }\n' > "$tmp/time.yaml"
printf 'datasets:\n  alert: { index: "*" }\n' > "$tmp/invalid.yaml"
rejects "gone-*:read=沒有" --steps 4 --datasets "$tmp/gone.yaml"
rejects "time_field src_ip 的型別是 ip" --steps 4 --datasets "$tmp/time.yaml"
rejects "第 2 行，datasets.alert.index" --steps 4 --datasets "$tmp/invalid.yaml"
rejects "把工具呼叫寫成一般文字" --llm-url "$llm/text" --llm-model qwen4 --steps 7
rejects "沒有呼叫工具" --llm-url "$llm/notool" --llm-model qwen4 --steps 7
rejects "缺少必填欄位" --llm-url "$llm/missing" --llm-model qwen4 --steps 7
rejects "max_model_len" --llm-url "$llm/short" --llm-model qwen4 --steps 7
rejects "沒有模型 other" --llm-url "$llm" --llm-model other --steps 7

docker run --rm --network host -v "$ES_MCP_SECRETS_DIR/es-api-key:/key:ro" -e ES_API_KEY_FILE=/key -e ES_URL="$es" es-mcp:dev \
  init-dataset --name alert --index "alert-rollover-*" > "$tmp/draft.yaml" 2>/dev/null
verify --steps 4-5 --datasets "$tmp/draft.yaml" > "$tmp/draft.out" || die "the init-dataset draft does not work: $(cat "$tmp/draft.out")"
ok "init-dataset draft starts es-mcp unchanged"

container=$(compose ps -q es-mcp)
docker inspect "$container" | python3 -I -c '
import json, sys
c = json.load(sys.stdin)[0]; h = c["HostConfig"]
assert c["Config"]["User"] == "65532:65532" and h["ReadonlyRootfs"] and h["CapDrop"] == ["ALL"]
assert h["SecurityOpt"] == ["no-new-privileges:true"], h["SecurityOpt"]
assert {b["HostIp"] for p in h["PortBindings"].values() for b in p} == {"127.0.0.1"}'
! compose logs es-mcp | grep 'NOT verified' >/dev/null || die "warning although ES_CA_CERT is set"
compose up -d --force-recreate es-mcp >/dev/null 2>&1
for _ in $(seq 30); do curl -sf "http://127.0.0.1:$ES_MCP_PORT/healthz" >/dev/null && break; sleep 1; done
compose logs es-mcp | grep 'NOT verified' >/dev/null || die "no warning without ES_CA_CERT"
verify --steps 6 --mcp-url "http://127.0.0.1:$ES_MCP_PORT" --mcp-token-file "$tmp/token" >/dev/null
ok "docker/compose.yaml: hardened, 127.0.0.1 only, with and without compose.ca.yaml"

export VLLM_BASE_URL=http://llm:8000/v1 VLLM_API_KEY=""
for _ in 1 2; do REPO=$REPO bash -euc "$(documented E1)"; done
mkdir "$OPENCODE_DIR/.opencode/skills/other-skill"
printf -- '---\nname: other-skill\ndescription: not allowed for data-analyst\n---\nOTHER-SKILL-BODY\n' > "$OPENCODE_DIR/.opencode/skills/other-skill/SKILL.md"
requests() { compose logs --no-log-prefix llm | grep "\"$1\"" | tail -n 1; }
audited() { compose logs --no-log-prefix es-mcp | grep '"target":"audit"' | grep "\"$1\"" | grep summarize_by_key >/dev/null; }

compose run --rm -T opencode mcp list < /dev/null 2>&1 | grep connected >/dev/null || die "opencode: es not connected"
compose run --rm -T opencode run --agent data-analyst "用 pipeline-ip-cross-protocol 分析 203.0.113.10" < /dev/null > "$tmp/opencode.out" 2>&1 ||
  die "opencode: $(tail -n 20 "$tmp/opencode.out")"
requests es_summarize_by_key | python3 -I -c '
import json, sys
r = json.loads(sys.stdin.read())
assert r["auth"] is None and r["model"] == "qwen4", r["auth"]
assert not {"bash", "write", "edit", "webfetch"} & set(r["tools"]), r["tools"]
assert len(r["results"]) == 4, r
denied, pipeline, basics, pivot = r["results"]
assert "OTHER-SKILL-BODY" not in denied, denied
assert "指定 IP 的跨協定事件關聯" in pipeline and "先探索" in basics
assert "| alert | 1 |" in pivot, pivot' || die "opencode: unexpected tool results: $(requests es_summarize_by_key)"
audited opencode || die "opencode: no audit record in es-mcp"
ok "opencode without internet and VLLM_API_KEY: pipeline skill, then es-mcp against Elasticsearch"

for _ in 1 2; do (token() { sed -n "s/^$1://p" "$ES_MCP_SECRETS_DIR/tokens"; }; eval "$(documented E2)"); done
compose run --rm -T hermes chat -q "用 pipeline-ip-cross-protocol 分析 203.0.113.10" < /dev/null > "$tmp/hermes.out" 2>&1 ||
  die "Hermes: $(tail -n 20 "$tmp/hermes.out")"
requests skill_view | python3 -I -c '
import json, sys
r = json.loads(sys.stdin.read())
assert "${" not in r["auth"] and r["model"] == "qwen4", r["auth"]
assert {"terminal", "write_file"} <= set(r["tools"]), r["tools"]
pipeline, pivot = r["results"]
assert "跨協定事件關聯" in pipeline, pipeline
assert "| alert | 1 |" in pivot, pivot' || die "Hermes: unexpected tool results: $(requests skill_view | cut -c1-3000)"
audited hermes || die "Hermes: no audit record in es-mcp"
ok "Hermes without internet: pipeline skill, then es-mcp against Elasticsearch"
