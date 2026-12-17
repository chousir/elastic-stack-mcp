"""把 Skill 與分析用模型放進 Open WebUI，或檢查部署結果。只用標準函式庫。

webui.py apply --admin FILE --skills DIR --model NAME --agent FILE -- <在 open-webui 容器內執行的指令前綴...>
webui.py check --admin FILE --skills DIR --tools NAME,NAME -- <同上>
結束碼 3：管理員無法登入。
"""

import argparse
import base64
import io
import json
import pathlib
import re
import subprocess
import sys
import time
import urllib.error
import urllib.request
import uuid
import zipfile

ANALYST = "data-analyst"
READ_ALL = [{"principal_type": "user", "principal_id": "*", "permission": "read"}]


class Api:
    def __init__(self, base="http://127.0.0.1:8080"):
        self.base, self.token = base, None

    def call(self, method, path, body=None, form=None):
        headers, data = {}, None
        if self.token:
            headers["Authorization"] = f"Bearer {self.token}"
        if form:
            boundary = uuid.uuid4().hex
            headers["Content-Type"] = f"multipart/form-data; boundary={boundary}"
            data = b""
            for disposition, content in form:
                data += f"--{boundary}\r\nContent-Disposition: form-data; {disposition}\r\n\r\n".encode() + content + b"\r\n"
            data += f"--{boundary}--\r\n".encode()
        elif body is not None:
            headers["Content-Type"], data = "application/json", json.dumps(body).encode()
        request = urllib.request.Request(self.base + path, data, headers, method=method)
        with urllib.request.urlopen(request, timeout=120) as response:
            return json.load(response)

    def wait(self):
        for _ in range(150):
            try:
                return self.call("GET", "/health")
            except OSError:
                time.sleep(2)
        sys.exit("Open WebUI 在 300 秒內沒有啟動")

    def login(self, admin):
        try:
            self.token = self.call("POST", "/api/v1/auths/signin", admin)["token"]
        except urllib.error.HTTPError as error:
            if error.code not in (400, 401, 403):
                raise
            print(f"Open WebUI 管理員 {admin['email']} 無法登入（HTTP {error.code}）", file=sys.stderr)
            sys.exit(3)


def import_skill(api, name, archive):
    upload = ('name="files"; filename="skill.zip"\r\nContent-Type: application/zip', base64.b64decode(archive))
    preview = api.call("POST", "/api/v1/skills/import/preview", form=[upload])[0]
    version = preview["expected_version_id"]
    decision = {"action": "replace", "expected_version_id": version} if preview["id_taken"] else {"action": "create"}
    reply = api.call("POST", "/api/v1/skills/import", form=[upload, ('name="decisions"', json.dumps([decision]).encode())])[0]
    if reply["status"] != "saved":
        sys.exit(f"Skill {name} 匯入失敗：{reply}")
    if not preview["id_taken"]:
        api.call("POST", f"/api/v1/skills/id/{preview['id']}/access/update", {"access_grants": READ_ALL})
    after = api.call("POST", "/api/v1/skills/import/preview", form=[upload])[0]["expected_version_id"]
    print(f"Skill {name}：{'沒有變更' if after == version else '已更新'}")
    return preview["id"]


def set_model(api, model, prompt, skills):
    tools = ["server:mcp:es"]
    try:
        current = api.call("GET", f"/api/v1/models/model?id={ANALYST}")
    except urllib.error.HTTPError as error:
        if error.code not in (401, 404):
            raise
        current = None
    if not current:
        api.call("POST", "/api/v1/models/create", {
            "id": ANALYST, "base_model_id": model, "name": "資料分析", "access_grants": READ_ALL,
            "params": {"system": prompt, "function_calling": "native"},
            "meta": {"description": "用 es-mcp 唯讀查詢 Elasticsearch", "toolIds": tools, "skillIds": skills}})
        print(f"模型 {ANALYST}：已更新")
        return
    # 使用者可能在網頁調整過模型：只補上缺少的 Skill、工具與模型名稱
    meta = current["meta"]
    merged = {key: list(dict.fromkeys([*(meta.get(key) or []), *wanted])) for key, wanted in (("toolIds", tools), ("skillIds", skills))}
    if current["base_model_id"] == model and all(meta.get(key) == value for key, value in merged.items()):
        print(f"模型 {ANALYST}：沒有變更")
        return
    form = {key: current[key] for key in ("id", "name", "params", "is_active")}
    api.call("POST", "/api/v1/models/model/update", {**form, "base_model_id": model, "meta": {**meta, **merged}})
    print(f"模型 {ANALYST}：已更新")


def check(api, expected_tools, skills):
    connections = api.call("GET", "/api/v1/configs/tool_servers")["TOOL_SERVER_CONNECTIONS"]
    connection = next((c for c in connections if (c.get("info") or {}).get("id") == "es"), None)
    if not connection:
        sys.exit("Open WebUI 沒有 es-mcp 的連線設定")
    try:
        specs = api.call("POST", "/api/v1/configs/tool_servers/verify", connection)["specs"]
    except urllib.error.HTTPError as error:
        sys.exit(f"Open WebUI 連不上 {connection['url']}：{error.read().decode()[:300]}")
    tools = sorted(s["name"] for s in specs)
    if tools != sorted(expected_tools):
        sys.exit(f"Open WebUI 看到的工具是 {tools}，應為 {sorted(expected_tools)}")
    found = {s["name"] for s in api.call("GET", "/api/v1/skills/")}
    if missing := sorted(set(skills) - found):
        sys.exit(f"Open WebUI 缺少 Skill：{missing}")
    models = {m["id"] for m in api.call("GET", "/api/models")["data"]}
    if ANALYST not in models:
        sys.exit(f"Open WebUI 沒有模型 {ANALYST}：連不上模型服務，或模型名稱不符。目前有 {sorted(models)}")
    print(f"Open WebUI：{len(tools)} 個工具、{len(skills)} 個 Skill、模型 {ANALYST}")


def remote():
    job = json.load(sys.stdin)
    api = Api()
    api.wait()
    api.login(job["admin"])
    if job["command"] == "check":
        check(api, job["tools"], job["skills"])
        return
    ids = [import_skill(api, name, archive) for name, archive in job["skills"].items()]
    set_model(api, job["model"], job["prompt"], ids)


def zipped(folder):
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w", zipfile.ZIP_DEFLATED) as archive:
        for path in sorted(p for p in folder.rglob("*") if p.is_file()):
            archive.write(path, path.relative_to(folder.parent))
    return base64.b64encode(buffer.getvalue()).decode()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("command", choices=["apply", "check"])
    parser.add_argument("--admin", required=True, type=pathlib.Path)
    parser.add_argument("--skills", required=True, type=pathlib.Path)
    parser.add_argument("--model")
    parser.add_argument("--agent", type=pathlib.Path)
    parser.add_argument("--tools", default="")
    split = sys.argv.index("--")
    args, prefix = parser.parse_args(sys.argv[1:split]), sys.argv[split + 1:]
    skills = sorted(p.parent for p in args.skills.glob("*/SKILL.md"))
    job = {"command": args.command, "admin": json.loads(args.admin.read_text(encoding="utf-8"))}
    if args.command == "apply":
        prompt = re.sub(r"\A---\n.*?\n---\n", "", args.agent.read_text(encoding="utf-8"), flags=re.S).strip()
        job |= {"skills": {p.name: zipped(p) for p in skills}, "model": args.model, "prompt": prompt}
    else:
        job |= {"skills": [p.name for p in skills], "tools": args.tools.split(",")}
    source = pathlib.Path(__file__).read_text(encoding="utf-8")
    command = [*prefix, "python3", "-I", "-c", source, "remote"]
    sys.exit(subprocess.run(command, input=json.dumps(job).encode(), check=False).returncode)


if __name__ == "__main__":
    remote() if sys.argv[1:] == ["remote"] else main()
