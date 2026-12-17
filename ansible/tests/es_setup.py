"""對測試 ES 寫入資料，並執行 docs/setup.md 第 2 步的請求。

es_setup.py <setup.md> <es url> <ca.crt> <elastic 密碼> <reader 密碼> <輸出目錄>
輸出：api-key（唯讀）、wide-key（權限過大）。
"""

import base64
import json
import pathlib
import re
import ssl
import sys
import urllib.request

setup, url, ca, admin_password, reader_password, out = sys.argv[1:]
tls = ssl.create_default_context(cafile=ca)


def admin(method, path, body=None):
    data = None if body is None else (body if isinstance(body, str) else json.dumps(body)).encode()
    request = urllib.request.Request(f"{url}/{path.lstrip('/')}", data, method=method, headers={
        "Content-Type": "application/json",
        "Authorization": "Basic " + base64.b64encode(f"elastic:{admin_password}".encode()).decode()})
    with urllib.request.urlopen(request, context=tls) as response:
        return json.load(response)


mappings = {"properties": {"@timestamp": {"type": "date"}, "src_ip": {"type": "ip"}, "dest_ip": {"type": "ip"},
                           "flow_id": {"type": "long"}, "event_type": {"type": "keyword"}}}
for protocol in ("alert", "http", "mail", "sip", "ike"):
    admin("PUT", f"{protocol}-rollover-000001", {"mappings": mappings})
admin("PUT", "assets", {"mappings": {"properties": {"ip": {"type": "ip"}, "owner": {"type": "keyword"}}}})
admin("POST", "assets/_doc?refresh=true", {"ip": "203.0.113.10", "owner": "lab"})
now = admin("GET", "_nodes/stats/os")["nodes"].popitem()[1]["timestamp"]
admin("POST", "alert-rollover-000001/_doc?refresh=true", {
    "@timestamp": now - 60_000, "event_type": "alert", "src_ip": "203.0.113.10", "dest_ip": "10.0.0.5", "flow_id": 1234567890123456789})
for protocol in ("http", "mail", "sip", "ike"):  # 驗證要求每個資料集都有資料
    admin("POST", f"{protocol}-rollover-000001/_doc?refresh=true", {
        "@timestamp": now - 60_000, "event_type": protocol, "src_ip": "192.0.2.1", "dest_ip": "192.0.2.2", "flow_id": 1})

section = re.search(r"^### 2\.1 .*?(?=^### |^## |\Z)", pathlib.Path(setup).read_text(encoding="utf-8"), re.M | re.S).group(0)
block = re.search(r"```console\n(.*?)```", section, re.S).group(1).replace("<自訂密碼>", json.dumps(reader_password)[1:-1])
requests = re.findall(r"^\s*(PUT|POST) (\S+)\n(.*?)(?=^\s*(?:PUT|POST) |\Z)", block, re.M | re.S)
assert len(requests) == 2, requests
for attempt in range(2):
    for method, path, body in requests:
        admin(method, path, body)
role = json.loads(requests[0][2])
key = admin("POST", "_security/api_key", {"name": "read", "role_descriptors": {"read": role}})
pathlib.Path(out, "api-key").write_text(key["encoded"])
pathlib.Path(out, "wide-key").write_text(admin("POST", "_security/api_key", {"name": "wide"})["encoded"])
