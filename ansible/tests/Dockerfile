# 測試專用：模擬部署主機（Debian 13 的 ansible-core，自帶 Docker daemon），並含 ansible-lint 與 kubeconform。
FROM rancher/k3s:v1.37.3-k3s1 AS k3s
FROM docker:29.10.2-dind AS docker

FROM debian:trixie-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ansible-core ca-certificates curl git iptables procps python3-venv xz-utils \
    && rm -rf /var/lib/apt/lists/* \
    && python3 -m venv /opt/lint \
    && /opt/lint/bin/pip install --no-cache-dir ansible-core==2.19.9 ansible-lint==26.11.1
COPY --from=docker /usr/local/bin/ /usr/local/bin/
COPY --from=docker /usr/local/libexec/docker/ /usr/local/libexec/docker/
COPY --from=k3s /bin/k3s /usr/local/bin/k3s
RUN ln -s k3s /usr/local/bin/kubectl
ARG KUBERNETES=1.37.0
RUN curl -fsSL https://github.com/yannh/kubeconform/releases/download/v0.8.0/kubeconform-linux-amd64.tar.gz | tar -xz -C /usr/local/bin kubeconform \
    && mkdir -p /schemas/v$KUBERNETES-standalone-strict \
    && for kind in configmap-v1 ingress-networking-v1 networkpolicy-networking-v1 persistentvolumeclaim-v1 pod-v1 secret-v1 service-v1 deployment-apps-v1; do \
         curl -fsSL https://raw.githubusercontent.com/yannh/kubernetes-json-schema/master/v$KUBERNETES-standalone-strict/$kind.json \
           -o /schemas/v$KUBERNETES-standalone-strict/$kind.json || exit 1; done
ENV KUBERNETES=$KUBERNETES
VOLUME /var/lib/docker
ENTRYPOINT []
CMD ["dind", "dockerd", "--log-level=error"]
