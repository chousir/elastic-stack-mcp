# shellcheck shell=bash
# 由 e2e-docker.sh 與 e2e-k8s.sh 載入：沒有外網的實驗環境。
# lab-host 模擬部署主機（自帶 Docker daemon），es.internal 是 TLS 的 Elasticsearch，llm.internal 是假模型。
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
REPO=$PWD
test_image=elastic-stack-mcp:ansible-test
es_image=docker.elastic.co/elasticsearch/elasticsearch:9.4.2
webui_image=ghcr.io/open-webui/open-webui:v0.14.0
hermes_image=nousresearch/hermes-agent:v1.0.1
opencode_image=ghcr.io/anomalyco/opencode:1.19.6
READER_PASSWORD='e2e "reader" $pass' ADMIN_PASSWORD=e2e-admin-password ELASTIC_PASSWORD=e2e-elastic-password
export READER_PASSWORD ADMIN_PASSWORD

ok() { echo "✓ $*"; }
die() { echo "FAIL: $*" >&2; exit 1; }
for image in "$test_image" es-mcp:dev "$es_image" "$hermes_image" "$opencode_image" "$webui_image"; do
  docker image inspect "$image" >/dev/null 2>&1 || die "沒有映像 $image"
done

tmp=$(mktemp -d)
containers=(lab-host lab-es lab-llm lab-k3s)
cleanup() {
  docker exec lab-host sh -c 'docker ps -aq | xargs -r docker rm -f -v' >/dev/null 2>&1 || true
  docker rm -f -v "${containers[@]}" >/dev/null 2>&1 || true
  docker network rm lab-offline >/dev/null 2>&1 || true
  docker run --rm --network none -v "$tmp:/t" --entrypoint sh "$test_image" -c 'rm -rf /t/*' >/dev/null 2>&1 || true
  rm -rf "$tmp"
}
trap cleanup EXIT
docker rm -f -v "${containers[@]}" >/dev/null 2>&1 || true
docker network inspect lab-offline >/dev/null 2>&1 || docker network create --internal --subnet 10.213.0.0/24 lab-offline >/dev/null

host() { docker exec -i -u ops -w /home/ops lab-host env HOME=/home/ops "$@"; }
host_sh() { host bash -euo pipefail -c "$1"; }
documented() { # documented <步驟>：setup.md 該步驟的第一個 bash 區塊
  python3 -I - "$REPO/docs/setup.md" "$1" <<'PY'
import pathlib, re, sys, textwrap
section = re.search(rf"^### {re.escape(sys.argv[2])} .*?(?=^### |^## |\Z)", pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"), re.M | re.S).group(0)
print(textwrap.dedent(re.search(r"^ *```bash\n(.*?)^ *```", section, re.M | re.S).group(1)))
PY
}
load_image() { # load_image <映像>：放進 lab-host 的 Docker（volume 會保留，第二次不必重新載入）
  local id; id=$(docker image inspect -f '{{.Id}}' "$1")
  [[ $(docker exec lab-host cat "/var/lib/docker/lab-${id#sha256:}" 2>/dev/null) == "$1" ]] && return
  docker save "$1" | docker exec -i lab-host docker load >/dev/null
  docker exec lab-host sh -c "echo '$1' > /var/lib/docker/lab-${id#sha256:}"
}
set_vars() { # set_vars <檔案> <名稱=YAML 值>...：像使用者一樣修改變數檔
  host python3 -I - "elastic-stack-mcp/ansible/group_vars/all/$1" "${@:2}" <<'PY'
import pathlib, re, sys
path = pathlib.Path(sys.argv[1]); text = path.read_text()
for item in sys.argv[2:]:
    name, value = item.split("=", 1)
    text, count = re.subn(rf"(?m)^{name}:.*$", lambda _: f"{name}: {value}", text)
    assert count == 1, name
path.write_text(text)
PY
}
play() { # play <playbook> [參數...]：輸出在 $tmp/play.log
  host bash -c 'cd elastic-stack-mcp/ansible && ansible-playbook "$@"' _ "$@" > "$tmp/play.log" 2>&1
}
deploy() { play "$@" || { tail -n 80 "$tmp/play.log"; die "ansible-playbook $*"; }; }
changed() { sed -n 's/.*changed=\([0-9]*\).*/\1/p' "$tmp/play.log" | tail -n 1; }
fails_with() { # fails_with <訊息> <playbook>
  if play "$2"; then die "應該失敗：$1"; fi
  tr -d '\n' < "$tmp/play.log" | tr -s ' ' | grep -F -- "$1" >/dev/null || { tail -n 60 "$tmp/play.log"; die "輸出沒有「$1」"; }
}
compose() { host docker compose --project-directory /home/ops/elastic-mcp "$@" < /dev/null; }
requests() { docker logs lab-llm 2>/dev/null | grep "\"$1\"" | tail -n 1; }

start_lab() {
  mkdir -p "$tmp/certs" "$tmp/out"
  docker run --rm --network none -u 0 -v "$tmp/certs:/c" --entrypoint bash "$es_image" -ec '
    cd /c
    for ca in ca other; do elasticsearch-certutil ca --silent --pem --out /c/$ca.zip; unzip -q $ca.zip -d x && mv x/ca $ca && rm -r x $ca.zip; done
    elasticsearch-certutil cert --silent --pem --name es --dns es.internal,localhost --ca-cert /c/ca/ca.crt --ca-key /c/ca/ca.key --out /c/es.zip
    unzip -q es.zip && rm es.zip && chmod -R a+rX .'
  docker run -d --name lab-es --network lab-offline --network-alias es.internal -v "$tmp/certs:/usr/share/elasticsearch/config/certs:ro" \
    -e discovery.type=single-node -e xpack.security.http.ssl.enabled=true -e xpack.security.http.ssl.certificate=certs/es/es.crt \
    -e xpack.security.http.ssl.key=certs/es/es.key -e xpack.license.self_generated.type=basic -e cluster.routing.allocation.disk.threshold_enabled=false \
    -e ELASTIC_PASSWORD="$ELASTIC_PASSWORD" -e ES_JAVA_OPTS="-Xms1g -Xmx1g" "$es_image" >/dev/null
  docker run -d --name lab-llm --network lab-offline --network-alias llm.internal --init -v "$REPO/ansible/tests/fake_llm.py:/fake_llm.py:ro" \
    --entrypoint /opt/hermes/.venv/bin/python3 "$hermes_image" -I /fake_llm.py >/dev/null
  docker run -d --name lab-host --privileged --network lab-offline -v elastic-stack-mcp-lab-docker:/var/lib/docker "$test_image" \
    sh -c 'groupadd docker; useradd -m -s /bin/bash -G docker ops; mkdir /lab; exec dind dockerd --log-level=error' >/dev/null
  for _ in $(seq 60); do docker exec lab-host docker info >/dev/null 2>&1 && break; sleep 1; done
  docker exec lab-host docker info >/dev/null 2>&1 || { docker logs --tail 20 lab-host; die "lab-host 的 Docker 沒有啟動"; }
  docker exec lab-host sh -c 'docker ps -aq | xargs -r docker rm -f -v; docker volume ls -q | xargs -r docker volume rm; docker network prune -f; rm -rf /home/ops/elastic-mcp' >/dev/null
  ! docker exec lab-host curl -sS --max-time 5 https://registry-1.docker.io/v2/ >/dev/null 2>&1 || die "實驗環境連得到外網"
  for image in "$@"; do load_image "$image"; done

  # 以工作目錄的內容（含未 commit 的修改）製作 airgap 套件
  mkdir -p "$tmp/src" "$tmp/packages"/{images,repo}
  git ls-files -z --cached --others --exclude-standard | while IFS= read -r -d '' f; do [[ ! -e $f ]] || printf '%s\0' "$f"; done |
    tar --null -T - -cf - | tar -xf - -C "$tmp/src"
  (cd "$tmp/src" && git init -q -b main && git add -A && git -c user.name=lab -c user.email=lab@example.internal commit -qm lab &&
    git bundle create -q "$tmp/packages/repo/elastic-stack-mcp.bundle" --all)
  docker save es-mcp:dev | gzip > "$tmp/packages/images/es-mcp.tar.gz"
  printf 'image\timages/es-mcp.tar.gz\tes-mcp:dev\t%s\t-\n' "$(docker image inspect -f '{{json .RootFS.Layers}}' es-mcp:dev | sha256sum | cut -d' ' -f1)" > "$tmp/packages/MANIFEST"
  (cd "$tmp/packages" && find . -type f ! -name SHA256SUMS -printf '%P\0' | xargs -0 sha256sum > SHA256SUMS)
  (cd "$tmp" && tar -cf elastic-stack-mcp-airgap-test.tar packages && sha256sum elastic-stack-mcp-airgap-test.tar > elastic-stack-mcp-airgap-test.tar.sha256)
  tar -C "$tmp" -cf - elastic-stack-mcp-airgap-test.tar elastic-stack-mcp-airgap-test.tar.sha256 | host tar -xf -

  for _ in $(seq 90); do
    docker exec -e P="$ELASTIC_PASSWORD" lab-es sh -c 'curl -sf --cacert config/certs/ca/ca.crt -u "elastic:$P" "https://localhost:9200/_cluster/health?wait_for_status=yellow" >/dev/null' && break
    sleep 2
  done
  docker cp "$tmp/certs/ca/ca.crt" lab-host:/lab/ca.crt && docker cp "$tmp/certs/other/ca.crt" lab-host:/lab/other.crt
  docker exec lab-host sh -c 'chmod a+r /lab/*.crt; install -d -o ops /lab/out; chown ops /lab'
  docker cp ansible/tests/es_setup.py lab-host:/lab/es_setup.py
  docker cp docs/setup.md lab-host:/lab/setup.md
  host python3 -I /lab/es_setup.py /lab/setup.md https://es.internal:9200 /lab/ca.crt "$ELASTIC_PASSWORD" "$READER_PASSWORD" /lab/out
  ok "沒有外網的部署主機、Elasticsearch 與假模型；docs/setup.md 第 2 步"

  host_sh "$(documented 1.1)" >/dev/null
  for _ in 1 2; do host_sh "$(documented 1.2)" > "$tmp/import.log" 2>&1 || { tail -n 20 "$tmp/import.log"; die "第 1.2 步"; }; done
  grep -q '通過：第 1,2 步' "$tmp/import.log" || die "第 1.2 步的結果：$(tail -n 5 "$tmp/import.log")"
  for _ in 1 2; do host_sh "$(documented 3.1)"; host_sh "$(documented 3.2)"; done
  [[ $(host stat -c %a elastic-stack-mcp/ansible/group_vars/all/secrets.yml) == 600 ]] || die "secrets.yml 的權限"
  [[ -z $(host git -C elastic-stack-mcp status --porcelain) ]] || die "secrets.yml 沒有被 git 忽略"
  set_vars main.yml datasets_file=/home/ops/elastic-mcp-config/datasets.yaml skills_dir=/home/ops/elastic-mcp-config/skills \
    es_url=https://es.internal:9200 vllm_base_url=http://llm.internal:8000/v1 es_ca_file=/lab/ca.crt
  set_vars secrets.yml es_password="$(python3 -I -c 'import json,os; print(json.dumps(os.environ["READER_PASSWORD"]))')" webui_admin_password="$ADMIN_PASSWORD"
  ok "docs/setup.md 第 1、3 步，可重複執行"
}
