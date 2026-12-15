#!/usr/bin/env bash
# 在可連網的 Debian 13（amd64）機器下載 airgap 套件到 packages/，並打包成 elastic-stack-mcp-airgap-<日期>.tar。見 download.md。
#   scripts/download.sh                 # 預設群組：project elastic clients debs bin
#   scripts/download.sh clients bin     # 只下載指定群組
#   scripts/download.sh vllm            # vLLM 只在明確指定時下載
set -euo pipefail
cd "$(dirname "$0")/.."

# 版本只定義在這裡（scripts/check.py 檢查其他檔案一致）
ELASTICSEARCH_IMAGE=docker.elastic.co/elasticsearch/elasticsearch:9.4.2
DISTROLESS_IMAGE=gcr.io/distroless/cc-debian13:nonroot
OPEN_WEBUI_IMAGE=ghcr.io/open-webui/open-webui:v0.14.0
HERMES_IMAGE=nousresearch/hermes-agent:v1.0.1
OPENCODE_IMAGE=ghcr.io/anomalyco/opencode:1.19.6
VLLM_IMAGE=vllm/vllm-openai:v0.35.0
OPENCODE_VERSION=v1.19.6
KUBECTL_VERSION=v1.37.4
DEBIAN_PACKAGES=(docker-ce docker-ce-cli containerd.io docker-buildx-plugin docker-compose-plugin git python3 curl ca-certificates)

out="$PWD/packages"
groups=("$@")
[[ ${#groups[@]} -gt 0 ]] || groups=(project elastic clients debs bin)
images_tsv="$out/.images.tsv" # file<TAB>tag<TAB>image id<TAB>repo digest
mkdir -p "$out"/{images,debs,bin,repo,skills}
touch "$images_tsv"

save() { # save <file> <image...>
  local file=$1; shift
  for image in "$@"; do
    docker image inspect "$image" >/dev/null 2>&1 || docker pull --platform linux/amd64 "$image"
  done
  echo "save $file: $*"
  docker save "$@" | gzip > "$out/images/$file"
  grep -v "^images/$file"$'\t' "$images_tsv" > "$images_tsv.new" || true
  for image in "$@"; do
    printf 'images/%s\t%s\t%s\t%s\n' "$file" "$image" \
      "$(docker image inspect -f '{{.Id}}' "$image")" \
      "$(docker image inspect -f '{{if .RepoDigests}}{{index .RepoDigests 0}}{{else}}-{{end}}' "$image")" >> "$images_tsv.new"
  done
  mv "$images_tsv.new" "$images_tsv"
}

project() {
  [[ -z "$(git status --porcelain)" ]] || echo "warning: uncommitted changes are NOT in the git bundle" >&2
  docker pull --platform linux/amd64 "$DISTROLESS_IMAGE"
  (cd es-mcp && docker build --target deps -t es-mcp:deps . && docker build -t es-mcp:dev .)
  save es-mcp.tar.gz es-mcp:dev es-mcp:deps "$DISTROLESS_IMAGE"
  git bundle create "$out/repo/elastic-stack-mcp.bundle" --all
  cp scripts/verify-offline.sh "$out/verify-offline.sh"
  rm -f "$out"/skills/*.zip
  python3 -I - skills "$out/skills" <<'PY'
import pathlib, sys, zipfile
src, dst = map(pathlib.Path, sys.argv[1:3])
for skill in sorted(p for p in src.iterdir() if (p / "SKILL.md").is_file()):
    with zipfile.ZipFile(dst / f"{skill.name}.zip", "w", zipfile.ZIP_DEFLATED) as z:
        for f in sorted(skill.rglob("*")):
            if f.is_file():
                z.write(f, f.relative_to(src))
PY
}

elastic() { save elasticsearch.tar.gz "$ELASTICSEARCH_IMAGE"; }

clients() {
  save open-webui.tar.gz "$OPEN_WEBUI_IMAGE"
  save hermes-agent.tar.gz "$HERMES_IMAGE"
  save opencode.tar.gz "$OPENCODE_IMAGE"
}

vllm() { save vllm-openai.tar.gz "$VLLM_IMAGE"; }

debs() {
  curl -fsSL https://download.docker.com/linux/debian/gpg -o "$out/debs/docker.asc"
  docker run --rm -v "$out/debs:/out" debian:trixie bash -euc '
    export DEBIAN_FRONTEND=noninteractive
    cp /var/lib/dpkg/status /tmp/base-status   # 依賴以乾淨的 Debian 13 為基準計算
    apt-get update -qq && apt-get install -y -qq ca-certificates >/dev/null
    echo "deb [arch=amd64 signed-by=/out/docker.asc] https://download.docker.com/linux/debian trixie stable" \
      > /etc/apt/sources.list.d/docker.list
    apt-get update -qq && apt-get clean
    apt-get install -y -qq --download-only -o Dir::State::status=/tmp/base-status "$@" >/dev/null
    cp /var/cache/apt/archives/*.deb /out/
    chown -R '"$(id -u):$(id -g)"' /out' _ "${DEBIAN_PACKAGES[@]}"
  ls "$out/debs" | grep -E '^(docker-ce|containerd)' || true
}

bin() {
  local k="$out/bin/kubectl" base="https://dl.k8s.io/release/$KUBECTL_VERSION/bin/linux/amd64"
  curl -fsSL "$base/kubectl" -o "$k"
  echo "$(curl -fsSL "$base/kubectl.sha256")  $k" | sha256sum -c --quiet && chmod +x "$k"

  local name=opencode-linux-x64.tar.gz
  curl -fsSL "https://github.com/anomalyco/opencode/releases/download/$OPENCODE_VERSION/$name" -o "$out/bin/$name"
  local digest
  digest=$(curl -fsSL "https://api.github.com/repos/anomalyco/opencode/releases/tags/$OPENCODE_VERSION" |
    python3 -I -c 'import json,sys; print(next(a["digest"] for a in json.load(sys.stdin)["assets"] if a["name"] == sys.argv[1]))' "$name")
  echo "${digest#sha256:}  $out/bin/$name" | sha256sum -c --quiet
}

for g in "${groups[@]}"; do
  case "$g" in
    project | elastic | clients | vllm | debs | bin) echo "== $g"; "$g" ;;
    *) echo "unknown group: $g (project elastic clients vllm debs bin)" >&2; exit 2 ;;
  esac
done

cd "$out"
find . -type f ! -name SHA256SUMS ! -name MANIFEST ! -name .images.tsv -printf '%P\0' | sort -z | xargs -0 sha256sum > SHA256SUMS
{
  printf '# elastic-stack-mcp airgap %s (git %s)\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$(git -C .. rev-parse --short HEAD)"
  printf '# file\t<path>\t<bytes>\n# image\t<file>\t<tag>\t<image id>\t<repo digest>\n'
  find . -type f ! -name MANIFEST ! -name SHA256SUMS ! -name .images.tsv -printf 'file\t%P\t%s\n' | sort
  sed 's/^/image\t/' .images.tsv | sort
} > MANIFEST
sha256sum MANIFEST >> SHA256SUMS

tarball="elastic-stack-mcp-airgap-$(date +%Y%m%d).tar"
tar -cf "../$tarball" --exclude=.images.tsv -C .. packages
(cd .. && sha256sum "$tarball" > "$tarball.sha256")
du -sh ./* "../$tarball"
