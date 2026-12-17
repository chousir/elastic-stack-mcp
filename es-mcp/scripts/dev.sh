#!/usr/bin/env bash
# Development tasks, all inside Docker (no local Rust toolchain needed).
#   scripts/dev.sh fmt    # rewrite sources with rustfmt
#   scripts/dev.sh check  # quick clippy (cached target volume), for the edit loop
#   scripts/dev.sh test   # repo rules (../scripts/check.py), fmt --check, clippy -D warnings, unit + integration tests, playbooks and manifests
#   scripts/dev.sh image  # runtime image es-mcp:dev
#   scripts/dev.sh e2e    # end-to-end against a real Elasticsearch 9.4.2 (docker compose)
#   scripts/dev.sh e2e-clients  # docs/setup.md and ansible/deploy-docker.yml on a host without internet, with a fake model
#   scripts/dev.sh e2e-k8s      # ansible/deploy-k8s.yml on k3s without internet
#
# Airgap: ES_MCP_OFFLINE=1 uses the loaded es-mcp:deps image (Rust toolchain and
# every crate from Cargo.lock) and builds with the network disabled. Changing
# dependencies still needs a machine with internet access (see ../README.md).
set -euo pipefail
cd "$(dirname "$0")/.."

build_args=()
if [[ "${ES_MCP_OFFLINE:-0}" == 1 ]]; then
  docker image inspect es-mcp:deps >/dev/null 2>&1 \
    || { echo "ES_MCP_OFFLINE=1 needs the es-mcp:deps image (docker load it first)" >&2; exit 1; }
  build_args=(--network=none --build-arg DEPS_IMAGE=es-mcp:deps --build-arg CARGO_NET_OFFLINE=true)
  if [[ -n "${ES_MCP_RUNTIME_IMAGE:-}" ]]; then
    build_args+=(--build-arg "RUNTIME_IMAGE=$ES_MCP_RUNTIME_IMAGE")
  fi
fi

deps_image() {
  if [[ "${ES_MCP_OFFLINE:-0}" != 1 ]]; then
    docker build -q --target deps -t es-mcp:deps . >/dev/null
  fi
}

ansible_image() {
  if [[ "${ES_MCP_OFFLINE:-0}" != 1 ]]; then
    docker build -q -t elastic-stack-mcp:ansible-test ../ansible/tests >/dev/null
  fi
}

case "${1:-test}" in
  fmt)
    deps_image
    docker run --rm -u "$(id -u):$(id -g)" -v "$PWD:/work" -w /work es-mcp:deps cargo fmt
    ;;
  check)
    deps_image
    docker run --rm --network=none -v "$PWD:/work:ro" -v "$PWD/../examples:/examples:ro" -v es-mcp-target:/target -e CARGO_TARGET_DIR=/target \
      -w /work es-mcp:deps cargo clippy --locked --offline --all-targets -- -D warnings
    ;;
  test)
    python3 -I ../scripts/check.py
    docker build "${build_args[@]}" --target test --build-context examples=../examples -t es-mcp:test .
    ansible_image
    docker run --rm --network none -v "$PWD/..:/repo:ro" elastic-stack-mcp:ansible-test bash /repo/ansible/tests/lint.sh
    ;;
  image)
    docker build "${build_args[@]}" -t es-mcp:dev .
    ;;
  e2e)
    exec e2e/run.sh
    ;;
  e2e-clients | e2e-k8s)
    ansible_image
    docker build -q "${build_args[@]}" -t es-mcp:dev . >/dev/null
    [[ $1 == e2e-k8s ]] && exec ../ansible/tests/e2e-k8s.sh
    exec ../ansible/tests/e2e-docker.sh
    ;;
  *)
    echo "usage: $0 {fmt|check|test|image|e2e|e2e-clients|e2e-k8s}" >&2
    exit 2
    ;;
esac
