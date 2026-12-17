#!/usr/bin/env bash
# 在可連網的 Debian 13（amd64）機器下載 airgap 套件到 packages/，並打包成 elastic-stack-mcp-airgap-<日期>.tar。見 download.md。
#   scripts/download.sh                 # 預設群組：project clients bin test
#   scripts/download.sh clients          # 只下載指定群組
set -euo pipefail
cd "$(dirname "$0")/.."

# 版本只定義在這裡（scripts/check.py 檢查其他檔案一致）
ELASTICSEARCH_IMAGE=docker.elastic.co/elasticsearch/elasticsearch:9.4.2
DISTROLESS_IMAGE=gcr.io/distroless/cc-debian13:nonroot
OPEN_WEBUI_IMAGE=ghcr.io/open-webui/open-webui:v0.14.0
HERMES_IMAGE=nousresearch/hermes-agent:v1.0.1
OPENCODE_IMAGE=ghcr.io/anomalyco/opencode:1.19.6
OPENCODE_VERSION=v1.19.6
K3S_IMAGE=rancher/k3s:v1.37.3-k3s1
K3S_SYSTEM_IMAGES=(rancher/mirrored-pause:3.10.2 rancher/mirrored-coredns-coredns:1.15.0 rancher/local-path-provisioner:v0.0.37
  rancher/mirrored-library-busybox:1.38.0)

out="$PWD/packages"
groups=("$@")
[[ ${#groups[@]} -gt 0 ]] || groups=(project clients bin test)
images_tsv="$out/.images.tsv" # file<TAB>tag<TAB>layers id<TAB>repo digest
mkdir -p "$out"/{images,bin,repo,skills}
touch "$images_tsv"

layers_id() { # 各層內容的雜湊；image id 會因 Docker 的儲存方式（overlay2、containerd）不同
  local layers; layers=$(docker image inspect -f '{{json .RootFS.Layers}}' "$1" 2>/dev/null) && sha256sum <<< "$layers" | cut -d' ' -f1
}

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
      "$(layers_id "$image")" \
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
  python3 -I - "$out/skills" skills examples/*/skills <<'PY'
import pathlib, sys, zipfile
dst = pathlib.Path(sys.argv[1])
for src in map(pathlib.Path, sys.argv[2:]):
    for skill in sorted(p for p in src.iterdir() if (p / "SKILL.md").is_file()):
        with zipfile.ZipFile(dst / f"{skill.name}.zip", "w", zipfile.ZIP_DEFLATED) as z:
            for f in sorted(skill.rglob("*")):
                if f.is_file():
                    z.write(f, f.relative_to(src))
PY
}

test() {
  docker build -t elastic-stack-mcp:ansible-test ansible/tests
  save test.tar.gz elastic-stack-mcp:ansible-test "$ELASTICSEARCH_IMAGE" "$K3S_IMAGE" "${K3S_SYSTEM_IMAGES[@]}"
}

clients() {
  save open-webui.tar.gz "$OPEN_WEBUI_IMAGE"
  save hermes-agent.tar.gz "$HERMES_IMAGE"
  save opencode.tar.gz "$OPENCODE_IMAGE"
}

bin() {
  local name=opencode-linux-x64.tar.gz
  curl -fsSL "https://github.com/anomalyco/opencode/releases/download/$OPENCODE_VERSION/$name" -o "$out/bin/$name"
  local digest
  digest=$(curl -fsSL "https://api.github.com/repos/anomalyco/opencode/releases/tags/$OPENCODE_VERSION" |
    python3 -I -c 'import json,sys; print(next(a["digest"] for a in json.load(sys.stdin)["assets"] if a["name"] == sys.argv[1]))' "$name")
  echo "${digest#sha256:}  $out/bin/$name" | sha256sum -c --quiet
}

for g in "${groups[@]}"; do
  case "$g" in
    project | clients | bin | test) echo "== $g"; "$g" ;;
    *) echo "unknown group: $g (project clients bin test)" >&2; exit 2 ;;
  esac
done

cd "$out"
find . -type f ! -name SHA256SUMS ! -name MANIFEST ! -name .images.tsv -printf '%P\0' | sort -z | xargs -0 sha256sum > SHA256SUMS
{
  printf '# elastic-stack-mcp airgap %s (git %s)\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$(git -C .. rev-parse --short HEAD)"
  printf '# file\t<path>\t<bytes>\n# image\t<file>\t<tag>\t<layers id>\t<repo digest>\n'
  find . -type f ! -name MANIFEST ! -name SHA256SUMS ! -name .images.tsv -printf 'file\t%P\t%s\n' | sort
  sed 's/^/image\t/' .images.tsv | sort
} > MANIFEST
sha256sum MANIFEST >> SHA256SUMS

tarball="elastic-stack-mcp-airgap-$(date +%Y%m%d).tar"
tar -cf "../$tarball" --exclude=.images.tsv -C .. packages
(cd .. && sha256sum "$tarball" > "$tarball.sha256")
du -sh ./* "../$tarball"
