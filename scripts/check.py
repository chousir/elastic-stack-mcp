#!/usr/bin/env python3
"""Repository rules checked by code instead of by memory.

Run by `es-mcp/scripts/dev.sh test` (python3 standard library only).
Each check prints what is wrong and where; exit status 1 when any fails.
"""

import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
SKILL_BODY_MAX = 2500
SKILLS_TOTAL_MAX = 15000
errors: list[str] = []


def read(path: str) -> str:
    return (ROOT / path).read_text(encoding="utf-8")


def cargo_dependencies() -> list[str]:
    names, section = [], None
    for line in read("es-mcp/Cargo.toml").splitlines():
        if line.startswith("["):
            section = line.strip()
        elif section in ("[dependencies]", "[dev-dependencies]"):
            m = re.match(r"([A-Za-z0-9_-]+)\s*=", line)
            if m:
                names.append(m.group(1))
    return names


def check_dependencies_documented() -> None:
    readme = read("README.md")
    for name in cargo_dependencies():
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


def frontmatter(text: str) -> tuple[dict[str, str], str]:
    m = re.match(r"---\n(.*?)\n---\n(.*)", text, re.S)
    if not m:
        return {}, text
    meta, key = {}, None
    for line in m.group(1).splitlines():
        top = re.match(r"([a-z_-]+):\s*(.*)", line)
        if top:
            key = top.group(1)
            meta[key] = top.group(2).strip().strip(">").strip()
        elif key == "description" and line.startswith("  "):
            meta[key] += line.strip()
    return meta, m.group(2)


def check_skills() -> None:
    total = 0
    for skill_md in sorted((ROOT / "soc-skills").glob("*/SKILL.md")):
        skill = skill_md.parent
        rel = skill_md.relative_to(ROOT)
        meta, body = frontmatter(skill_md.read_text(encoding="utf-8"))
        if meta.get("name") != skill.name:
            errors.append(f"{rel}: frontmatter name 要等於資料夾名稱 `{skill.name}`")
        if not meta.get("description"):
            errors.append(f"{rel}: 缺少 description（沒有的 skill 不會被模型看到）")
        if len(body) > SKILL_BODY_MAX:
            errors.append(f"{rel}: 本文 {len(body)} 字元，上限 {SKILL_BODY_MAX}（細節移到 references/）")
        total += len(body)
        linked = set(re.findall(r"\]\((references/[^)#]+)\)", body))
        for link in sorted(linked):
            if not (skill / link).is_file():
                errors.append(f"{rel}: 連結 `{link}` 不存在")
        for ref in sorted((skill / "references").glob("*.md")):
            if ref.relative_to(skill).as_posix() not in linked:
                errors.append(f"{rel}: 沒有連結到 `{ref.relative_to(skill)}`（模型找不到它）")
    if total > SKILLS_TOTAL_MAX:
        errors.append(f"soc-skills: 所有 SKILL.md 本文共 {total} 字元，上限 {SKILLS_TOTAL_MAX}")


def check_ecs_aliases() -> None:
    config = read("es-mcp/config/protocols.yaml")
    block = re.search(r"^ecs_aliases:\n((?:  .*\n)+)", config, re.M).group(1)
    aliases = re.findall(r"^\s+([\w.@-]+):\s*([\w.@-]+)", block, re.M)
    rows = [l for l in read("soc-skills/soc-data-catalog/references/ecs-vs-eve.md").splitlines() if l.startswith("|")]
    for ecs, eve in aliases:
        if not any(f"`{ecs}`" in r and f"`{eve}`" in r for r in rows):
            errors.append(f"ecs-vs-eve.md: 缺少 `{ecs}` → `{eve}`（protocols.yaml 的 ecs_aliases 有）")


def check_eval_tools() -> None:
    registered = set(re.findall(r'name = "([a-z_]+)",\n\s+description', read("es-mcp/src/mcp.rs")))
    for n, line in enumerate(read("eval/mini-eval.yaml").splitlines(), 1):
        m = re.match(r"\s+(tools|tools_any):\s*\[(.*)\]", line)
        if m:
            for tool in (t.strip() for t in m.group(2).split(",")):
                if tool not in registered:
                    errors.append(f"eval/mini-eval.yaml:{n}: 工具 `{tool}` 不存在（mcp.rs 沒有註冊）")


def check_download_versions() -> None:
    script, doc = read("scripts/download.sh"), read("download.md")
    for name, value in re.findall(r"^([A-Z_]+(?:IMAGE|VERSION))=(\S+)", script, re.M):
        if value not in doc:
            errors.append(f"download.md: 沒有寫到 {name}={value}（scripts/download.sh）")


for check in (check_dependencies_documented, check_env_documented, check_skills,
              check_ecs_aliases, check_eval_tools, check_download_versions):
    check()
if errors:
    print("scripts/check.py 發現問題：", *errors, sep="\n  - ", file=sys.stderr)
    sys.exit(1)
print("scripts/check.py: ok")
