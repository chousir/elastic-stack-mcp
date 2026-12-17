#!/usr/bin/env bash
# 在 elastic-stack-mcp:ansible-test 內執行，不需要網路與 Docker daemon：語法、ansible-lint，並以替身的
# docker 與 kubectl 跑完兩份 playbook，再檢查產生的 compose.yaml 與 K8s manifest。
set -euo pipefail
cp -r /repo /tmp/repo
cd /tmp/repo/ansible
rm -f group_vars/all/secrets.yml
die() { echo "FAIL: $*" >&2; exit 1; }

for playbook in deploy-*.yml; do ansible-playbook --syntax-check "$playbook" >/dev/null; done
PATH="/opt/lint/bin:$PATH" ansible-lint -q 2>/tmp/lint.err || { cat /tmp/lint.err; die "ansible-lint"; }

mkdir -p /tmp/stub /tmp/out
cat > /tmp/stub/kubectl <<'STUB'
#!/usr/bin/env bash
case " $* " in
  *" apply -f - ") cat > "/tmp/out/$(date +%s%N).yaml"; echo "x configured" ;;
  *" get pod "*) echo '{"status": {"phase": "Succeeded"}}' ;;
esac
STUB
printf '#!/bin/sh\nexit 0\n' > /tmp/stub/docker
chmod +x /tmp/stub/*
echo 'apiVersion: v1' > /tmp/kubeconfig
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -keyout /dev/null -out /tmp/ca.crt -subj /CN=test 2>/dev/null
cp -r /tmp/repo/skills /tmp/skills && cp -r /tmp/repo/examples/suricata/skills/. /tmp/skills/

cat > /tmp/base.json <<'JSON'
{"datasets_file": "/tmp/repo/examples/suricata/datasets.yaml", "skills_dir": "/tmp/skills", "es_url": "https://es.example:9200",
 "vllm_base_url": "http://vllm.example:8000/v1", "es_password": "p\"a:s$s #'\\w", "webui_admin_password": "admin $pass'\"word",
 "k8s_kubeconfig": "/tmp/kubeconfig", "k8s_es_mcp_image": "registry.internal/es-mcp:dev", "k8s_webui_image": "registry.internal:5000/open-webui:v0.14.0",
 "k8s_es_mcp_service_type": "NodePort", "k8s_es_mcp_allowed_cidrs": ["10.0.0.0/24"], "k8s_es_mcp_url": "http://10.0.0.11:30080"}
JSON
cat > /tmp/full.json <<'JSON'
{"es_password": "", "es_username": "", "es_api_key": "a2V5", "es_ca_file": "/tmp/ca.crt", "vllm_api_key": "v$key", "es_mcp_auth_token": true,
 "docker_extra_hosts": ["es.example:10.0.0.5"], "k8s_image_pull_secret": "regcred", "k8s_storage_class": "fast", "k8s_webui_service_type": "NodePort",
 "k8s_ingress_host": "es-mcp.example", "k8s_ingress_class": "nginx", "k8s_ingress_tls_secret": "tls", "k8s_ingress_namespace": "ingress",
 "k8s_ingress_annotations": {"example/a": "b"}}
JSON
echo '{"webui_enabled": false, "hermes_enabled": false, "opencode_enabled": false, "k8s_es_mcp_service_type": "ClusterIP", "k8s_es_mcp_url": "", "k8s_es_mcp_allowed_cidrs": [], "webui_admin_password": ""}' > /tmp/minimal.json
play() { # play <playbook> <部署目錄> <變數檔...>
  local playbook=$1 dir=$2 name args=(); shift 2
  for name in "$@"; do args+=(-e "@/tmp/$name.json"); done
  PATH="/tmp/stub:$PATH" ansible-playbook "$playbook" --skip-tags verify "${args[@]}" -e "deploy_dir=$dir" > /tmp/play.log 2>&1
}
for case in "base" "base full" "base minimal"; do
  read -ra vars <<< "$case"
  dir="/tmp/deploy-${case// /-}"
  for playbook in deploy-docker.yml deploy-k8s.yml; do
    play "$playbook" "$dir-$playbook" "${vars[@]}" || { tail -n 40 /tmp/play.log; die "$playbook（$case）"; }
    [[ ! -e $dir-$playbook/compose.yaml ]] || docker compose --project-directory "$dir-$playbook" --profile '*' config > "$dir-$playbook.yaml"
  done
done
kubeconform -strict -summary -kubernetes-version "$KUBERNETES" -schema-location '/schemas/{{ .NormalizedKubernetesVersion }}-standalone{{ .StrictSuffix }}/{{ .ResourceKind }}{{ .KindSuffix }}.json' /tmp/out
python3 -I - <<'PY'
import base64, json, pathlib, yaml
base = json.load(open("/tmp/base.json"))
full = yaml.safe_load(open("/tmp/deploy-base-full-deploy-docker.yml.yaml"))["services"]
plain = yaml.safe_load(open("/tmp/deploy-base-deploy-docker.yml/compose.yaml"))["services"]
es = plain["es-mcp"]
assert es["ports"] == ["127.0.0.1:8080:8080"] and es["read_only"] and es["cap_drop"] == ["ALL"], es
assert es["user"].split(":")[0] != "0", es["user"]
assert "ES_MCP_CLIENT_TOKENS_FILE" not in es["environment"] and "ES_CA_CERT" not in es["environment"]
assert full["es-mcp"]["environment"]["ES_MCP_CLIENT_TOKENS_FILE"] and full["es-mcp"]["environment"]["ES_CA_CERT"]
assert full["hermes"]["environment"]["VLLM_API_KEY"] == "v$$key", full["hermes"]["environment"]
assert "docker.sock" not in json.dumps([plain, full])
secret = pathlib.Path("/tmp/deploy-base-deploy-docker.yml/es-mcp/secrets/es-password")
assert secret.read_text() == base["es_password"] and secret.stat().st_mode & 0o777 == 0o600
tokens = pathlib.Path("/tmp/deploy-base-full-deploy-docker.yml/es-mcp/secrets/tokens").read_text().splitlines()
assert [line.split(":")[0] for line in tokens] == ["openwebui", "hermes", "opencode", "verify"] and len(tokens[3]) == 55, len(tokens)
documents = [d for f in pathlib.Path("/tmp/out").iterdir() for d in yaml.safe_load_all(f.read_text())]
passwords = [base64.b64decode(d["data"]["WEBUI_ADMIN_PASSWORD"]).decode() for d in documents if d["kind"] == "Secret" and d["metadata"]["name"] == "open-webui"]
assert passwords and set(passwords) == {base["webui_admin_password"]}, passwords
PY

rejects() { # rejects <playbook> <訊息> <變數 JSON>
  echo "$3" > /tmp/bad.json
  if play "$1" /tmp/deploy-bad base bad; then die "應拒絕：$3"; fi
  tr -d '\n' < /tmp/play.log | tr -s ' ' | grep -F -- "$2" >/dev/null || { cat /tmp/play.log; die "沒有「$2」"; }
}
rejects deploy-docker.yml "datasets_file 要填" '{"datasets_file": ""}'
rejects deploy-docker.yml "elastic-query-basics/SKILL.md" '{"skills_dir": "/tmp"}'
rejects deploy-docker.yml "要剛好填一個" '{"es_api_key": "k"}'
rejects deploy-docker.yml "要剛好填一個" '{"es_password": ""}'
rejects deploy-docker.yml "容器內連不到" '{"vllm_base_url": "http://localhost:8000/v1"}'
rejects deploy-docker.yml "es_ca_file 找不到" '{"es_ca_file": "/no/ca.crt"}'
rejects deploy-k8s.yml "k8s_es_mcp_image 要填內部 registry" '{"k8s_es_mcp_image": "es-mcp:dev"}'
rejects deploy-k8s.yml "本機的 Hermes 與 opencode" '{"k8s_es_mcp_service_type": "ClusterIP"}'
echo "ansible/tests/lint.sh: ok"
