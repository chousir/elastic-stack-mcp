#!/usr/bin/env bash
# Builds the test image, starts Elasticsearch 9.4.2 and runs tests/e2e_*.rs against it.
# Never point this at a real cluster: the test deletes and recreates indices.
set -euo pipefail
cd "$(dirname "$0")/.."
scripts/dev.sh test >/dev/null 2>&1 || { echo "unit tests failed: run scripts/dev.sh test" >&2; exit 1; }
compose=(docker compose -f e2e/compose.yaml)
trap '"${compose[@]}" down -v --remove-orphans >/dev/null 2>&1' EXIT
"${compose[@]}" up --abort-on-container-exit --exit-code-from tests --attach tests
