#!/usr/bin/env bash
# 在沒有外網的環境對 k3s 執行 deploy-k8s.yml，本機的 opencode 與 Hermes 經 NodePort 連到 es-mcp。
set -euo pipefail
. "$(dirname "$0")/lab.sh"
k3s_image=rancher/k3s:v1.37.3-k3s1
k3s_images=(rancher/mirrored-pause:3.10.2 rancher/mirrored-coredns-coredns:1.15.0 rancher/local-path-provisioner:v0.0.37 rancher/mirrored-library-busybox:1.38.0)
for image in "$k3s_image" "${k3s_images[@]}"; do
  docker image inspect "$image" >/dev/null 2>&1 || die "沒有映像 $image"
done
start_lab "$hermes_image" "$opencode_image"

docker run -d --name lab-k3s --privileged --network lab-offline --ip 10.213.0.30 --tmpfs /run --tmpfs /var/run \
  -v elastic-stack-mcp-lab-k3s:/var/lib/rancher/k3s/agent/containerd --entrypoint sh "$k3s_image" \
  -c 'ip route add default via 10.213.0.1; exec k3s "$@"' k3s server --flannel-iface=eth0 --disable traefik,metrics-server,servicelb --tls-san 10.213.0.30 --node-ip 10.213.0.30 >/dev/null
for _ in $(seq 90); do docker exec lab-k3s kubectl get nodes 2>/dev/null | grep ' Ready ' >/dev/null && break; sleep 2; done
docker exec lab-k3s kubectl get nodes | grep ' Ready ' >/dev/null || { docker logs --tail 40 lab-k3s; die "k3s 沒有啟動"; }
import() { # import <本機映像> <k3s 中的名稱>
  docker exec lab-k3s ctr -n k8s.io images ls -q | grep -xF "$2" >/dev/null && [[ $1 != es-mcp:dev ]] && return
  docker tag "$1" "$2"
  docker save "$2" | docker exec -i lab-k3s ctr -n k8s.io images import - >/dev/null || { docker logs --tail 15 lab-k3s 2>&1 | cut -c1-400; die "匯入 $2"; }
  [[ $2 == "docker.io/$1" ]] || docker rmi "$2" >/dev/null # docker.io/ 前綴是同一個 tag
}
import es-mcp:dev registry.internal/es-mcp:dev
import "$webui_image" registry.internal/open-webui:v0.14.0
for image in "${k3s_images[@]}"; do
  import "$image" "docker.io/$image"
done
docker exec lab-k3s cat /etc/rancher/k3s/k3s.yaml | sed 's/127.0.0.1/10.213.0.30/' | host sh -c 'umask 077; mkdir -p .kube; cat > .kube/config'
kube() { host kubectl -n elastic-mcp "$@" < /dev/null; }
# 叢集內的 Pod 用 CoreDNS，把 es.internal 與 llm.internal 指到測試服務
ip() { docker inspect -f '{{(index .NetworkSettings.Networks "lab-offline").IPAddress}}' "$1"; }
docker exec -i lab-k3s kubectl apply -f - >/dev/null <<YAML
apiVersion: v1
kind: ConfigMap
metadata: { name: coredns-custom, namespace: kube-system }
data:
  lab.server: |
    internal:53 {
      hosts {
        $(ip lab-es) es.internal
        $(ip lab-llm) llm.internal
      }
    }
YAML
for _ in $(seq 60); do docker exec lab-k3s kubectl -n kube-system get deployment coredns >/dev/null 2>&1 && break; sleep 2; done
docker exec lab-k3s kubectl -n kube-system rollout restart deployment/coredns >/dev/null
docker exec lab-k3s kubectl -n kube-system rollout status deployment/coredns --timeout=120s >/dev/null || die "CoreDNS 沒有啟動"
ok "k3s"

fails_with "k8s_es_mcp_image 要填內部 registry" deploy-k8s.yml
set_vars main.yml k8s_es_mcp_image=registry.internal/es-mcp:dev k8s_webui_image=registry.internal/open-webui:v0.14.0 \
  k8s_es_mcp_service_type=NodePort "k8s_es_mcp_allowed_cidrs=[\"$(ip lab-host)/32\"]" k8s_es_mcp_url=http://10.213.0.30:30080
deploy deploy-k8s.yml
for text in "權限只有 datasets.yaml 中索引" "沒有 client 認證" "opencode：es-mcp 已連線，4 個 Skill" "Hermes：6 個工具，4 個 Skill" "Open WebUI：6 個工具、4 個 Skill" "警告：es-mcp 開放給叢集外連線"; do
  grep -qF "$text" "$tmp/play.log" || { tail -n 60 "$tmp/play.log"; die "輸出沒有「$text」"; }
done
ok "deploy-k8s.yml：帳號密碼、NodePort，驗證全部通過，並警告沒有 client 認證"
pods() { kube get pods -o name | sort | tr '\n' ' '; }
before=$(pods)
deploy deploy-k8s.yml
[[ $(changed) == 0 && $(pods) == "$before" ]] || { grep -B3 '^changed' "$tmp/play.log"; die "重跑有變更：$(changed)"; }
ok "重跑沒有任何變更"

compose run --rm -T opencode run --agent data-analyst "用 pipeline-ip-cross-protocol 分析 203.0.113.10" > "$tmp/client.log" 2>&1 || die "opencode：$(tail -n 20 "$tmp/client.log")"
requests es_summarize_by_key | grep -F '| alert | 1 |' >/dev/null || die "opencode 沒有查到資料"
ok "本機 opencode 經 NodePort 查到 ES 的資料"

# NetworkPolicy：允許的網段是 lab-host，其他來源（同網段的 lab-llm、叢集內的其他 Pod）連不到
reach_python='import urllib.request,sys; print(urllib.request.urlopen(sys.argv[1], timeout=5).read().decode())'
host curl -sf --max-time 5 http://10.213.0.30:30080/healthz >/dev/null || die "允許的網段連不到 es-mcp"
if docker exec lab-llm /opt/hermes/.venv/bin/python3 -I -c "$reach_python" http://10.213.0.30:30080/healthz >/dev/null 2>&1; then die "未允許的來源連得到 es-mcp"; fi
kube exec deployment/open-webui -- python3 -I -c "$reach_python" http://es-mcp:8080/healthz >/dev/null || die "Open WebUI 連不到 es-mcp"
host kubectl -n default run probe --image=registry.internal/open-webui:v0.14.0 --image-pull-policy=Never --restart=Never --command -- sleep 600 < /dev/null >/dev/null
host kubectl -n default wait --for=condition=Ready pod/probe --timeout=120s < /dev/null >/dev/null
if host kubectl -n default exec probe -- python3 -I -c "$reach_python" http://es-mcp.elastic-mcp:8080/healthz < /dev/null >/dev/null 2>&1; then die "其他 Pod 連得到 es-mcp"; fi
ok "NetworkPolicy：只有 Open WebUI 與允許的網段連得到"

host_sh 'printf "datasets:\n  a: { index: \"*\" }\n" > /lab/bad.yaml; cp elastic-mcp-config/datasets.yaml /lab/keep.yaml; cp /lab/bad.yaml elastic-mcp-config/datasets.yaml'
fails_with "第 2 行，datasets.a.index" deploy-k8s.yml
[[ $(pods) == "$before" ]] || die "datasets.yaml 有錯時動到了執行中的 Pod"
host_sh 'cp /lab/keep.yaml elastic-mcp-config/datasets.yaml; echo "# 變更" >> elastic-mcp-config/datasets.yaml'
set_vars main.yml es_mcp_auth_token=true
deploy deploy-k8s.yml
grep -q '沒有 token 時回 401' "$tmp/play.log" || die "沒有檢查 401"
! grep -q '警告：es-mcp 開放給叢集外連線' "$tmp/play.log" || die "有 client 認證時不應警告"
[[ $before != *"$(kube get pods -l app.kubernetes.io/name=es-mcp -o name | head -n 1)"* ]] || die "datasets.yaml 變更後沒有換新 Pod"
ok "datasets.yaml 有錯時在部署前停止；變更後換新 Pod；client token 生效"

set_vars main.yml hermes_enabled=false opencode_enabled=false webui_enabled=false k8s_es_mcp_service_type=ClusterIP k8s_es_mcp_url='""'
deploy deploy-k8s.yml
[[ -z $(host docker ps -aq) ]] || die "停用本機 client 後容器還在"
[[ -z $(kube get deployment open-webui --ignore-not-found -o name) && -n $(kube get pvc open-webui -o name) ]] || die "停用 Open WebUI 後應移除 Deployment、保留 PVC"
ok "只部署 es-mcp：移除停用的 client，保留 Open WebUI 的 PVC"
