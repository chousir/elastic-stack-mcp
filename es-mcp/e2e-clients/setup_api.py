"""Runs the requests documented in docs/setup.md against the test Elasticsearch.

setup_api.py <setup.md> <es url> <ca.crt> <elastic password> <out dir>
Writes es-api-key (as documented) and wide-key (created without role_descriptors).
"""

import base64
import json
import pathlib
import re
import ssl
import sys
import urllib.request

setup, url, ca, admin_password, out = sys.argv[1:]
USER, PASSWORD = "es-mcp-reader", "e2e-reader-password"
tls = ssl.create_default_context(cafile=ca)


def call(user, password, method, path, body=None):
    request = urllib.request.Request(f"{url}/{path.lstrip('/')}", body and body.encode(), method=method, headers={
        "Content-Type": "application/json",
        "Authorization": "Basic " + base64.b64encode(f"{user}:{password}".encode()).decode()})
    with urllib.request.urlopen(request, context=tls) as response:
        return json.load(response)


def documented(step):
    section = re.search(rf"^### {step}\. .*?(?=^##|\Z)", pathlib.Path(setup).read_text(encoding="utf-8"), re.M | re.S).group(0)
    block = re.search(r"```console\n(.*?)```", section, re.S).group(1).replace("<es-mcp-reader 的密碼>", PASSWORD)
    requests = re.findall(r"^\s*(GET|PUT|POST) (\S+)\n(.*?)(?=^\s*(?:GET|PUT|POST) |\Z)", block, re.M | re.S)
    assert requests, f"{step}: no requests"
    return [(method, path, body.strip() or None) for method, path, body in requests]


def admin(method, path, body=None):
    return call("elastic", admin_password, method, path, body and json.dumps(body))


mappings = {"properties": {"@timestamp": {"type": "date"}, "src_ip": {"type": "ip"}, "dest_ip": {"type": "ip"},
                           "flow_id": {"type": "long"}, "event_type": {"type": "keyword"}}}
for protocol in ("alert", "http", "mail", "sip", "ike"):
    admin("PUT", f"{protocol}-rollover-000001", {"mappings": mappings})
now = admin("GET", "_nodes/stats/os")["nodes"].popitem()[1]["timestamp"]
admin("POST", "alert-rollover-000001/_doc?refresh=true", {
    "@timestamp": now - 60_000, "event_type": "alert", "src_ip": "203.0.113.10", "dest_ip": "10.0.0.5", "flow_id": 1234567890123456789})
for protocol in ("http", "mail", "sip", "ike"):  # verify-offline.sh expects data in every dataset
    admin("POST", f"{protocol}-rollover-000001/_doc?refresh=true", {
        "@timestamp": now - 60_000, "event_type": protocol, "src_ip": "192.0.2.1", "dest_ip": "192.0.2.2", "flow_id": 1})

for attempt in range(2):  # every step must be repeatable
    for request in documented("B1"):
        call("elastic", admin_password, *request)
    for request in documented("B2"):
        reply = call(USER, PASSWORD, *request)
        assert "expiration" not in reply, reply
pathlib.Path(out, "es-api-key").write_text(reply["encoded"])
wide = call(USER, PASSWORD, "POST", "_security/api_key", '{"name": "wide"}')
pathlib.Path(out, "wide-key").write_text(wide["encoded"])
