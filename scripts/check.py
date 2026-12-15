#!/usr/bin/env python3
"""Repository rules. Run by `es-mcp/scripts/dev.sh test`; exit 1 when any fails."""

import os
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
SKIP_DIRS = {".git", "target", "packages", "node_modules"}
TEXT_SUFFIXES = {".md", ".rs", ".sh", ".py", ".yaml", ".yml", ".json", ".toml", ""}
SKILL_MAX_LINES = 150
REMOVED_PATHS = [r"soc-skills", r"soc-(?:data-catalog|esql-patterns|alert-triage|protocol-hunting)", r"(?<![\w-])eval/", r"mini-eval", r"suricata_ai_agent_elasticsearch"]
GENERIC_SKILL_FORBIDDEN = [
    "suricata", "eve", "ecs", "alert", "alerts", "signature", "http", "smtp", "mail", "email", "sip", "ike",
    "ipsec", "voip", "dns", "tls", "flow_id", "community_id", "src_ip", "dest_ip", "app_proto",
    "soc", "siem", "ids", "ips", "ioc", "malware", "phishing", "exploit", "attack", "attacker", "threat",
    "告警", "攻擊", "威脅", "資安", "惡意", "入侵", "釣魚", "漏洞", "獵捕", "分流",
]
TOOL_NAME = re.compile(r"^(?:get|run|inspect|correlate|pivot|list|search|query|create|update|delete)_[a-z_]+$")
INSECURE = [
    (re.compile(r"ES_MCP_ALLOW_INSECURE_HTTP"), "ES_MCP_ALLOW_INSECURE_HTTP"),
    (re.compile(r"\bcurl\b[^\n]*\s(?:-k|--insecure)\b"), "curl -k/--insecure"),
    (re.compile(r"NODE_TLS_REJECT_UNAUTHORIZED"), "NODE_TLS_REJECT_UNAUTHORIZED"),
    (re.compile(r"(?i)(?:verify_certs|ssl_verify|tls_verify|verify_ssl)\W{1,3}false"), "停用憑證驗證"),
    (re.compile(r"(?i)insecure[-_]skip[-_]tls[-_]verify"), "insecure-skip-tls-verify"),
]
errors: list[str] = []


def read(path: str) -> str:
    return (ROOT / path).read_text(encoding="utf-8")


def rel(path: pathlib.Path) -> str:
    return path.relative_to(ROOT).as_posix()


def text_files() -> list[pathlib.Path]:
    found = []
    for dirpath, dirnames, filenames in os.walk(ROOT):
        dirnames[:] = sorted(d for d in dirnames if d not in SKIP_DIRS)
        for name in sorted(filenames):
            path = pathlib.Path(dirpath, name)
            if path.suffix in TEXT_SUFFIXES and name != "Cargo.lock":
                found.append(path)
    return found


FILES = text_files()
MARKDOWN = [p for p in FILES if p.suffix == ".md"]


def fenced_blocks(text: str) -> list[str]:
    return re.findall(r"^\s*```[^\n]*\n(.*?)^\s*```", text, re.M | re.S)


def outside_fences(text: str) -> str:
    return re.sub(r"^\s*```[^\n]*\n.*?^\s*```", "", text, flags=re.M | re.S)


def registered_tools() -> set[str]:
    return set(re.findall(r'name = "([a-z_]+)",\n\s+description', read("es-mcp/src/mcp.rs")))


def check_dependencies_documented() -> None:
    readme = read("README.md")
    names, section = [], None
    for line in read("es-mcp/Cargo.toml").splitlines():
        if line.startswith("["):
            section = line.strip()
        elif section in ("[dependencies]", "[dev-dependencies]"):
            m = re.match(r"([A-Za-z0-9_-]+)\s*=", line)
            if m:
                names.append(m.group(1))
    for name in names:
        if not re.search(rf"(?<![\w-]){re.escape(name)}(?![\w-])", readme):
            errors.append(f"README.md: Rust 相依 `{name}` 沒有列在相依表（Cargo.toml 有）")
    rust = re.search(r"ARG RUST_VERSION=(\S+)", read("es-mcp/Dockerfile")).group(1)
    if f"rust:{rust}-slim-trixie" not in readme:
        errors.append(f"README.md: 相依表的 Rust 映像要寫成 `rust:{rust}-slim-trixie`（Dockerfile）")


def check_env_documented() -> None:
    readme = read("es-mcp/README.md")
    used = set()
    for src in (ROOT / "es-mcp/src").rglob("*.rs"):
        used |= set(re.findall(r'"((?:ES|ES_MCP)_[A-Z_]+)"', src.read_text(encoding="utf-8")))
    for name in sorted(used):
        if f"`{name}`" not in readme:
            errors.append(f"es-mcp/README.md: 環境變數 `{name}` 沒有說明（程式有讀取）")


def check_versions() -> None:
    script = read("scripts/download.sh")
    doc = read("download.md")
    defined = dict(re.findall(r"^([A-Z_]+(?:IMAGE|VERSION))=(\S+)", script, re.M))
    for name, value in defined.items():
        if value not in doc:
            errors.append(f"download.md: 沒有寫到 {name}={value}（scripts/download.sh）")
    images = {v.rsplit(":", 1)[0]: v.rsplit(":", 1)[1] for k, v in defined.items() if k.endswith("IMAGE")}
    es_version = images["docker.elastic.co/elasticsearch/elasticsearch"]
    products = {
        "Elasticsearch": es_version,
        "Kibana": es_version,
        "Open WebUI": images["ghcr.io/open-webui/open-webui"],
        "Hermes Agent": images["nousresearch/hermes-agent"],
        "vLLM": images["vllm/vllm-openai"],
        "opencode": defined["OPENCODE_VERSION"],
        "kubectl": defined["KUBECTL_VERSION"],
    }
    for path in FILES:
        if path == ROOT / "scripts/download.sh":
            continue
        text = path.read_text(encoding="utf-8")
        for repo, tag in images.items():
            for found in re.findall(rf"{re.escape(repo)}:([\w.-]+)", text):
                if found != tag:
                    errors.append(f"{rel(path)}: `{repo}:{found}` 與 scripts/download.sh 的 `{tag}` 不一致")
        for product, version in products.items():
            for found in re.findall(rf"{re.escape(product)}(?:\s*\|)?\s*[（(]?\s*`?v?(\d+\.\d+\.\d+)", text):
                if found != version.lstrip("v"):
                    errors.append(f"{rel(path)}: {product} {found} 與 scripts/download.sh 的 {version} 不一致")


def check_removed_paths() -> None:
    me = pathlib.Path(__file__).resolve()
    for path in FILES:
        if path == me:
            continue
        for n, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
            for pattern in REMOVED_PATHS:
                if re.search(pattern, line):
                    errors.append(f"{rel(path)}:{n}: 引用已刪除的路徑（{pattern}）")


def check_markdown_paths() -> None:
    top = {p.name for p in ROOT.iterdir() if p.is_dir() and p.name not in SKIP_DIRS}
    top |= {p.name for p in (ROOT / "es-mcp").iterdir() if p.is_dir()} - SKIP_DIRS
    for path in MARKDOWN:
        text = path.read_text(encoding="utf-8")
        prose = outside_fences(text)
        for link in re.findall(r"\]\(([^)\s#]+)(?:#[^)]*)?\)", prose):
            if re.match(r"[a-z]+:", link):
                continue
            if not (path.parent / link).exists():
                errors.append(f"{rel(path)}: 連結 `{link}` 不存在")
        for token in re.findall(r"`([^`\s]+)`", prose):
            token = token.rstrip("/")
            if "/" not in token or re.search(r"[<>*{}$:=@]", token) or token.startswith("/"):
                continue
            first = token.lstrip("./").split("/", 1)[0]
            if first not in top:
                continue
            bases = [ROOT, path.parent, ROOT / "es-mcp"]
            if not any((base / token).exists() for base in bases):
                errors.append(f"{rel(path)}: 路徑 `{token}` 不存在")


def check_skills() -> None:
    tools = registered_tools()
    skills = sorted((ROOT / "skills").glob("*/SKILL.md"))
    if not skills:
        errors.append("skills/: 沒有任何 SKILL.md")
    for skill_md in skills:
        name = rel(skill_md)
        text = skill_md.read_text(encoding="utf-8")
        m = re.match(r"---\n(.*?)\n---\n", text, re.S)
        meta = dict(re.findall(r"^([a-z_-]+):\s*(.*)$", m.group(1), re.M)) if m else {}
        if meta.get("name") != skill_md.parent.name:
            errors.append(f"{name}: frontmatter name 要等於資料夾名稱 `{skill_md.parent.name}`")
        if "description" not in meta:
            errors.append(f"{name}: 缺少 description")
        lines = text.count("\n") + 1
        if lines > SKILL_MAX_LINES:
            errors.append(f"{name}: {lines} 行，上限 {SKILL_MAX_LINES}")
        lower = text.lower()
        for word in GENERIC_SKILL_FORBIDDEN:
            if re.search(rf"(?<![\w-]){re.escape(word)}(?![\w-])", lower):
                errors.append(f"{name}: 通用 Skill 不得包含協定或資安關鍵字 `{word}`")
    for path in [*sorted((ROOT / "skills").rglob("*.md")), *sorted((ROOT / "pipelines").rglob("*.md"))]:
        for token in set(re.findall(r"`([a-z_]+)`", path.read_text(encoding="utf-8"))):
            if TOOL_NAME.match(token) and token not in tools:
                errors.append(f"{rel(path)}: 工具 `{token}` 不存在（es-mcp 註冊的工具：{', '.join(sorted(tools))}）")


def check_pipelines() -> None:
    tools = registered_tools()
    skills = {p.parent.name for p in (ROOT / "skills").glob("*/SKILL.md")}
    required = re.findall(r"^\| `(## [^`]+)` \|", read("pipelines/README.md"), re.M)
    if not required:
        errors.append("pipelines/README.md: 找不到必備段落表")
    dirs = sorted(p for p in (ROOT / "pipelines").iterdir() if p.is_dir())
    if not dirs:
        errors.append("pipelines/: 沒有任何 pipeline")
    for d in dirs:
        workflow = d / "workflow.md"
        if not workflow.is_file():
            errors.append(f"{rel(d)}: 缺少 workflow.md")
            continue
        headings = re.findall(r"^## .+$", outside_fences(workflow.read_text(encoding="utf-8")), re.M)
        present = [h for h in headings if h in required]
        missing = [h for h in required if h not in headings]
        if missing:
            errors.append(f"{rel(workflow)}: 缺少段落 {', '.join(missing)}")
        elif present != required:
            errors.append(f"{rel(workflow)}: 段落順序要是 {', '.join(required)}")
        section = re.search(r"^## 使用工具與 Skill\n(.*?)(?=^## |\Z)", workflow.read_text(encoding="utf-8"), re.M | re.S)
        if section:
            named = set(re.findall(r"`([a-z_-]+)`", section.group(1)))
            if not named & tools:
                errors.append(f"{rel(workflow)}: 「使用工具與 Skill」沒有列出任何 es-mcp 工具")
            for token in sorted(named - tools - skills):
                errors.append(f"{rel(workflow)}: 「使用工具與 Skill」中的 `{token}` 不是 es-mcp 工具或 skills/ 中的 Skill")


def check_no_insecure_tls() -> None:
    whole = [p for p in FILES if rel(p).startswith(("es-mcp/k8s/", "clients/")) or p.suffix == ".sh"]
    whole += [ROOT / "es-mcp/kustomization.yaml", ROOT / "es-mcp/Dockerfile"]
    whole = [p for p in whole if not rel(p).startswith(("es-mcp/e2e/", "es-mcp/tests/"))]
    for path in sorted(set(whole)):
        text = path.read_text(encoding="utf-8")
        for pattern, label in INSECURE:
            if pattern.search(text):
                errors.append(f"{rel(path)}: 不得出現 {label}")
    for path in (ROOT / "es-mcp").rglob("*.rs"):
        if "danger_accept_invalid" in path.read_text(encoding="utf-8"):
            errors.append(f"{rel(path)}: 不得出現 danger_accept_invalid_*")
    for path in MARKDOWN:
        for block in fenced_blocks(path.read_text(encoding="utf-8")):
            for pattern, label in INSECURE:
                if pattern.search(block):
                    errors.append(f"{rel(path)}: 程式碼區塊不得出現 {label}")


for check in (check_dependencies_documented, check_env_documented, check_versions, check_removed_paths,
              check_markdown_paths, check_skills, check_pipelines, check_no_insecure_tls):
    check()
if errors:
    print("scripts/check.py 發現問題：", *errors, sep="\n  - ", file=sys.stderr)
    sys.exit(1)
print("scripts/check.py: ok")
