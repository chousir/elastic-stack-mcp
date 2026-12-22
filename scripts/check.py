#!/usr/bin/env python3
"""Repository rules. Run by `es-mcp/scripts/dev.sh test`; exit 1 when any fails."""

import json
import os
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
SKIP_DIRS = {".git", "target", "packages", "node_modules"}
TEXT_SUFFIXES = {".md", ".html", ".rs", ".sh", ".py", ".yaml", ".yml", ".json", ".toml", ".j2", ""}
SKILL_MAX_LINES = 150
REMOVED_PATHS = [r"soc-skills", r"soc-(?:data-catalog|esql-patterns|alert-triage|protocol-hunting)", r"(?<![\w-])eval/", r"mini-eval", r"suricata_ai_agent_elasticsearch", r"(?<![\w-])pipelines/", r"config\.stdio\.yaml",
                 r"protocols\.yaml", r"soc-analyst", r"soc[-_]es(?!-http)(?![\w-]*:?\s*# CHANGE)", r"correlate_by_flow", r"pivot_entity_summary", r"UNTRUSTED_LOG_DATA",
                 r"es-mcp/(?:k8s|docker|e2e-clients)/", r"kustomiz", r"compose\.ca\.yaml", r"setup\.env", r"opencode\.(?:local|remote)\.json", r"config\.http\.yaml"]
SRC_FORBIDDEN = re.compile(r"suricata|src_ip|dest_ip|flow_id|community_id|signature_id|alert-rollover|\beve\b|\bsoc\b", re.I)
PIPELINE_PREFIX = "pipeline-"
MIN_CONTEXT = 65536
SETUP_FIELDS = ["執行位置", "指令", "預期結果", "失敗時"]
GENERIC_SKILL_FORBIDDEN = [
    "suricata", "eve", "ecs", "alert", "alerts", "signature", "http", "smtp", "mail", "email", "sip", "ike",
    "ipsec", "voip", "dns", "tls", "flow_id", "community_id", "src_ip", "dest_ip", "app_proto",
    "soc", "siem", "ids", "ips", "ioc", "malware", "phishing", "exploit", "attack", "attacker", "threat",
    "告警", "攻擊", "威脅", "資安", "惡意", "入侵", "釣魚", "漏洞", "獵捕", "分流",
]
TOOL_NAME = re.compile(r"^(?:get|run|inspect|correlate|summarize|pivot|list|search|query|create|update|delete)_[a-z_]+$")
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


def config_keys() -> set[str]:
    return set(re.findall(r"^\s+pub ([a-z_]+):", read("es-mcp/src/config.rs"), re.M))


def registered_tools() -> set[str]:
    return set(re.findall(r'name = "([a-z_]+)",\n\s+description', read("es-mcp/src/mcp.rs")))


def check_dependencies_documented() -> None:
    readme = read("es-mcp/README.md")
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
            errors.append(f"es-mcp/README.md: Rust 相依 `{name}` 沒有列在相依表（Cargo.toml 有）")
    rust = re.search(r"ARG RUST_VERSION=(\S+)", read("es-mcp/Dockerfile")).group(1)
    if f"rust:{rust}-slim-trixie" not in readme:
        errors.append(f"es-mcp/README.md: 相依表的 Rust 映像要寫成 `rust:{rust}-slim-trixie`（Dockerfile）")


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
        "opencode": defined["OPENCODE_VERSION"],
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


def check_src_is_generic() -> None:
    for path in sorted((ROOT / "es-mcp/src").rglob("*.rs")):
        code = path.read_text(encoding="utf-8").split("#[cfg(test)]\nmod tests", 1)[0]
        for n, line in enumerate(code.splitlines(), 1):
            for word in sorted(set(SRC_FORBIDDEN.findall(line))):
                errors.append(f"{rel(path)}:{n}: 程式不得綁定特定資料，出現 `{word}`")


def check_generic_words(name: str, text: str) -> None:
    for word in GENERIC_SKILL_FORBIDDEN:
        if re.search(rf"(?<![\w-]){re.escape(word)}(?![\w-])", text.lower()):
            errors.append(f"{name}: 通用內容不得包含協定或資安關鍵字 `{word}`")


def frontmatter(text: str) -> dict[str, str]:
    m = re.match(r"---\n(.*?)\n---\n", text, re.S)
    if not m:
        return {}
    fields = re.findall(r"^([a-z_-]+):[ \t]*(.*(?:\n[ \t]+.*)*)", m.group(1), re.M)
    return {key: " ".join(re.sub(r"^[>|][+-]?\s", "", value).split()) for key, value in fields}


def check_skills() -> None:
    tools = registered_tools()
    folders = [ROOT / "skills", *sorted((ROOT / "examples").glob("*/skills"))]
    skills = [p for folder in folders for p in sorted(folder.glob("*/SKILL.md"))]
    names = {p.parent.name for p in skills}
    if len(names) != len(skills):
        errors.append("skills/ 與 examples/*/skills/ 的 Skill 名稱重複")
    for d in (d for folder in folders for d in folder.iterdir()):
        if d.is_dir() and not (d / "SKILL.md").is_file():
            errors.append(f"{rel(d)}: 缺少 SKILL.md")
    for skill_md in skills:
        if (skill_md.parent.parent == ROOT / "skills") == skill_md.parent.name.startswith(PIPELINE_PREFIX):
            errors.append(f"{rel(skill_md)}: skills/ 只放通用 Skill，pipeline 放在 examples/<名稱>/skills/")
    descriptions: dict[str, str] = {}
    for skill_md in skills:
        name, folder = rel(skill_md), skill_md.parent.name
        text = skill_md.read_text(encoding="utf-8")
        meta = frontmatter(text)
        if meta.get("name") != folder:
            errors.append(f"{name}: frontmatter name 要等於資料夾名稱 `{folder}`")
        if not re.fullmatch(r"[a-z0-9]+(-[a-z0-9]+)*", folder):
            errors.append(f"{name}: 資料夾名稱只能用小寫英數字與單一 -")
        description = meta.get("description", "")
        if not description:
            errors.append(f"{name}: 缺少 description")
        elif description in descriptions:
            errors.append(f"{name}: description 與 {descriptions[description]} 重複")
        descriptions[description] = name
        lines = text.count("\n") + 1
        if lines > SKILL_MAX_LINES:
            errors.append(f"{name}: {lines} 行，上限 {SKILL_MAX_LINES}")
        for token in sorted(set(re.findall(rf"`({PIPELINE_PREFIX}[a-z0-9-]+)`", text)) - names):
            errors.append(f"{name}: 引用的 Skill `{token}` 不存在")
        check_esql_params(name, text)
        if folder.startswith(PIPELINE_PREFIX):
            check_pipeline(name, text, tools, names)
            continue
        check_generic_words(name, text)
    for agent in sorted((ROOT / "ansible/roles/opencode/files").glob("*.md")):
        check_generic_words(rel(agent), agent.read_text(encoding="utf-8"))
    keys = config_keys()
    for path in MARKDOWN:
        for token in set(re.findall(r"`([a-z_]+)`", path.read_text(encoding="utf-8"))):
            if TOOL_NAME.match(token) and token not in tools | keys:
                errors.append(f"{rel(path)}: 工具 `{token}` 不存在（es-mcp 註冊的工具：{', '.join(sorted(tools))}）")


def check_esql_params(name: str, text: str) -> None:
    for block, after in re.findall(r"```esql\n(.*?)```[^\S\n]*\n((?:[^\S\n]*\n)*[^\n]*)", text, re.S):
        code = re.sub(r'"""(?:.|\n)*?"""|"(?:\\.|[^"\\])*"', '""', block)
        used = set(re.findall(r"(?<!\?)\?([a-z_][a-z0-9_]*)", code))
        line = re.match(r"\s*參數：`(\{.*\})`\s*$", after)
        given: set[str] = set()
        if line:
            try:
                given = set(json.loads(line.group(1)))
            except json.JSONDecodeError as e:
                errors.append(f"{name}: 參數不是 JSON（{e}）：{line.group(1)}")
                continue
        if used != given:
            errors.append(f"{name}: ES|QL 用到的參數 {sorted(used)} 與下一行「參數：`{{…}}`」的 {sorted(given)} 不一致：{block.strip().splitlines()[0]}")


def check_pipeline(name: str, text: str, tools: set[str], skills: set[str]) -> None:
    required = re.findall(r"^\| `(## [^`]+)` \|", read("skills/README.md"), re.M)
    if not required:
        errors.append("skills/README.md: 找不到 pipeline 必備段落表")
    headings = re.findall(r"^## .+$", outside_fences(text), re.M)
    missing = [h for h in required if h not in headings]
    if missing:
        errors.append(f"{name}: 缺少段落 {', '.join(missing)}")
    elif [h for h in headings if h in required] != required:
        errors.append(f"{name}: 段落順序要是 {', '.join(required)}")
    section = re.search(r"^## 使用工具與 Skill\n(.*?)(?=^## |\Z)", text, re.M | re.S)
    named = set(re.findall(r"`([a-z_-]+)`", section.group(1))) if section else set()
    if section and not named & tools:
        errors.append(f"{name}: 「使用工具與 Skill」沒有列出任何 es-mcp 工具")
    for token in sorted(named - tools - skills):
        errors.append(f"{name}: 「使用工具與 Skill」中的 `{token}` 不是 es-mcp 工具或 skills/ 中的 Skill")
    for token in sorted(set(re.findall(r"載入 `([^`]+)`", text)) - skills):
        errors.append(f"{name}: 要載入的 Skill `{token}` 不存在")


def check_model_defaults() -> None:
    variables = read("ansible/group_vars/all/main.yml")
    vllm = read("clients/vllm/README.md")
    found = {
        "ansible/group_vars/all/main.yml": (re.search(r"^vllm_model: (\S+)$", variables, re.M), re.search(r"^vllm_context_length: (\d+)$", variables, re.M)),
        "clients/vllm/README.md": (re.search(r"--served-model-name[ =](\S+)", vllm), re.search(r"--max-model-len[ =](\d+)", vllm)),
    }
    if len({m and m.group(1) for m, _ in found.values()}) != 1:
        errors.append(f"模型名稱不一致：{ {p: m and m.group(1) for p, (m, _) in found.items()} }")
    for path, (_, length) in found.items():
        if not length or int(length.group(1)) < MIN_CONTEXT:
            errors.append(f"{path}: context 至少要 {MIN_CONTEXT}")


def check_ansible() -> None:
    defined: set[str] = set()
    for name in ("main.yml", "secrets.example.yml"):
        path = f"ansible/group_vars/all/{name}"
        lines = read(path).splitlines()
        for n, line in enumerate(lines):
            if m := re.match(r"([a-z0-9_]+):", line):
                defined.add(m.group(1))
                if n == 0 or not re.match(r"# .*[\u4e00-\u9fff]", lines[n - 1]):
                    errors.append(f"{path}:{n + 1}: 變數 `{m.group(1)}` 的上一行要有一行中文說明")
    used = "\n".join(p.read_text(encoding="utf-8") for p in FILES if rel(p).startswith("ansible/") and not rel(p).startswith(("ansible/group_vars/", "ansible/tests/")))
    for name in sorted(defined):
        dynamic = name.endswith("_image") and name.removesuffix("_image") in ("es_mcp", "webui", "hermes", "opencode")
        if not dynamic and not re.search(rf"\b{name}\b", used):
            errors.append(f"ansible/group_vars/all: 變數 `{name}` 沒有任何 role 使用")
    documented = [p for p in MARKDOWN if rel(p) == "docs/setup.md" or rel(p).startswith("clients/")]
    for path in documented:
        for name in set(re.findall(r"`((?:es|k8s|webui|hermes|opencode|vllm|docker)_[a-z0-9_]+)(?:: [^`]*)?`", path.read_text(encoding="utf-8"))):
            if name not in defined:
                errors.append(f"{rel(path)}: 變數 `{name}` 不在 ansible/group_vars/all")
    if "ansible/group_vars/all/secrets.yml" not in read(".gitignore").splitlines():
        errors.append(".gitignore: 缺少 ansible/group_vars/all/secrets.yml")
    for path in FILES:
        if not rel(path).startswith("ansible/") or rel(path).startswith("ansible/tests/"):
            continue
        text = path.read_text(encoding="utf-8")
        if "docker.sock" in text:
            errors.append(f"{rel(path)}: 不得掛載 docker.sock")
        for module in set(re.findall(r"\b(?:community\.[a-z_]+|kubernetes\.core|ansible\.posix)", text)):
            errors.append(f"{rel(path)}: 只能用 ansible.builtin 模組，出現 `{module}`")
    for template in sorted((ROOT / "ansible/roles").glob("*/templates/compose-service.yaml.j2")):
        if "\n    logging: *logging\n" not in template.read_text(encoding="utf-8"):
            errors.append(f"{rel(template)}: 每個 compose 服務要有 `logging: *logging`（log 輪替）")
    for client in ("opencode/templates/opencode.json.j2", "hermes/templates/config.yaml.j2", "webui/templates/webui.env.j2"):
        if "es_mcp_tool_timeout" not in read(f"ansible/roles/{client}"):
            errors.append(f"ansible/roles/{client}: MCP 逾時要用 es_mcp_tool_timeout（查詢逾時 + 30 秒），不可寫死")
    service = read("ansible/roles/es_mcp/templates/compose-service.yaml.j2")
    if not re.search(r'^    ports:\n      - "127\.0\.0\.1:[^\n]*\n    \S', service, re.M):
        errors.append("ansible/roles/es_mcp/templates/compose-service.yaml.j2: es-mcp 只能綁 127.0.0.1")


def check_no_shell_functions() -> None:
    for path in MARKDOWN:
        for block in re.findall(r"^\s*```(?:bash|sh|shell)\n(.*?)^\s*```", path.read_text(encoding="utf-8"), re.M | re.S):
            for found in re.findall(r"^\s*(?:function\s+[\w-]+|[\w-]+\s*\(\)\s*[{(])", block, re.M):
                errors.append(f"{rel(path)}: 程式碼區塊不得定義 shell 函式 `{found.strip()}`")


def script_flags(path: str) -> set[str]:
    return set(re.findall(r"^\s+(--[a-z0-9-]+)\)", read(path), re.M))


def check_setup() -> None:
    name = "docs/setup.md"
    text = read(name)
    steps = [s for s in re.split(r"^### ", text, flags=re.M)[1:] if re.match(r"\d", s)]
    if not steps:
        errors.append(f"{name}: 沒有任何步驟（### 數字標題）")
    for step in steps:
        title = step.splitlines()[0]
        body = re.split(r"^## ", step, flags=re.M)[0]
        for field in SETUP_FIELDS:
            if not re.search(rf"^- \*\*{field}\*\*：", body, re.M):
                errors.append(f"{name}: 步驟「{title}」缺少「{field}」")
    flags = script_flags("scripts/verify-offline.sh")
    for block in [*fenced_blocks(text), *re.findall(r"`([^`\n]+)`", outside_fences(text))]:
        joined = re.sub(r"\\\n\s*", " ", block)
        for path in re.findall(r"~/elastic-stack-mcp/([\w./-]+)", joined):
            if not (ROOT / path.rstrip("/")).exists():
                errors.append(f"{name}: 路徑 `{path}` 不存在")
        for line in joined.splitlines():
            if "verify-offline.sh" in line:
                for flag in set(re.findall(r"(?<!\S)(--[a-z0-9-]+)", line)) - flags:
                    errors.append(f"{name}: verify-offline.sh 沒有參數 {flag}")


def check_no_insecure_tls() -> None:
    whole = [p for p in FILES if rel(p).startswith(("ansible/", "clients/")) or p.suffix == ".sh"]
    whole += [ROOT / "es-mcp/Dockerfile"]
    whole = [p for p in whole if not rel(p).startswith(("es-mcp/e2e/", "es-mcp/tests/"))]
    for path in sorted(set(whole)):
        text = path.read_text(encoding="utf-8")
        for pattern, label in INSECURE:
            if pattern.search(text):
                errors.append(f"{rel(path)}: 不得出現 {label}")
    # ES_CA_CERT 未設定是唯一不驗證憑證的情況
    client = "es-mcp/src/es_client.rs"
    branch = re.compile(r"match &cfg\.ca_cert_pem \{\n\s+Some\(pem\) => \{.*?\n\s+\}\n\s+None => builder\.danger_accept_invalid_certs\(true\),\n\s+\}", re.S)
    if not branch.search(read(client)):
        errors.append(f"{client}: danger_accept_invalid_certs 只能在 cfg.ca_cert_pem 為 None 的分支")
    for path in (ROOT / "es-mcp").rglob("*.rs"):
        count = len(re.findall(r"danger_accept_invalid|dangerous\(\)", path.read_text(encoding="utf-8")))
        if count != (1 if rel(path) == client else 0):
            errors.append(f"{rel(path)}: 不得出現 danger_accept_invalid_*")
    script = "scripts/verify-offline.sh"
    for path in FILES:
        if path.suffix not in (".sh", ".yaml", ".yml", ".json", ".md"):
            continue
        text = path.read_text(encoding="utf-8")
        if rel(path) == script:
            text = text.replace('if [[ -n $ca ]]; then es_tls=(--cacert "$ca"); else es_tls=(--insecure); fi', "", 1)
        if re.search(r"(?<![\w-])--insecure\b", text):
            errors.append(f"{rel(path)}: 不得出現 --insecure")
    for path in MARKDOWN:
        for block in fenced_blocks(path.read_text(encoding="utf-8")):
            for pattern, label in INSECURE:
                if pattern.search(block):
                    errors.append(f"{rel(path)}: 程式碼區塊不得出現 {label}")


for check in (check_dependencies_documented, check_env_documented, check_versions, check_removed_paths,
              check_markdown_paths, check_src_is_generic, check_skills, check_model_defaults, check_ansible, check_no_shell_functions, check_setup, check_no_insecure_tls):
    check()
if errors:
    print("scripts/check.py 發現問題：", *errors, sep="\n  - ", file=sys.stderr)
    sys.exit(1)
print("scripts/check.py: ok")
