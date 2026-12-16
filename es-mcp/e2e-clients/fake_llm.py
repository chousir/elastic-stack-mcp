"""OpenAI-compatible server with scripted tool calls; logs one JSON line per request.

/v1 behaves like a correctly configured vLLM. /text, /missing, /short and
/notool are prefixes for the misconfigurations verify-offline.sh must report.
"""

import http.server
import json

PIPELINE = "pipeline-ip-cross-protocol"
PIVOT = {"entity_type": "ip", "value": "203.0.113.10", "time_range": "24h"}


def plan(tools):
    if "skill" in tools:  # opencode
        return [("skill", {"name": "other-skill"}), ("skill", {"name": PIPELINE}),
                ("skill", {"name": "elastic-query-basics"}), ("soc-es_pivot_entity_summary", PIVOT)]
    if "skill_view" in tools:  # Hermes
        name = "mcp__soc_es__pivot_entity_summary"
        pivot = (name, PIVOT) if name in tools else ("tool_call", {"name": name, "arguments": PIVOT})
        return [("skill_view", {"name": PIPELINE}), pivot]
    if "get_field_catalog" in tools:  # verify-offline.sh
        return [("get_field_catalog", {"protocol": "alert"})]
    return []


class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def reply(self, body, content_type="application/json"):
        self.send_response(200)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        length = 32768 if self.path.startswith("/short/") else 65536
        self.reply(json.dumps({"object": "list", "data": [{"id": "qwen4", "object": "model", "max_model_len": length}]}).encode())

    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        messages = request["messages"]
        tools = [t["function"]["name"] for t in request.get("tools", [])]
        last_user = max((i for i, m in enumerate(messages) if m["role"] == "user"), default=0)
        turn = sum(1 for m in messages[last_user:] if m.get("tool_calls"))
        print(json.dumps({
            "path": self.path, "auth": self.headers.get("Authorization"), "model": request["model"], "tools": tools,
            "turn": turn, "results": [m["content"] for m in messages[last_user:] if m["role"] == "tool"],
        }, ensure_ascii=False), flush=True)

        steps = plan(tools)
        message, finish = {"role": "assistant", "content": "FAKE-LLM-DONE"}, "stop"
        if turn < len(steps):
            name, arguments = steps[turn]
            if self.path.startswith("/missing/"):
                arguments = {}
            if self.path.startswith("/text/"):
                message["content"] = f"<tool_call>\n<function={name}>\n</function>\n</tool_call>"
            elif not self.path.startswith("/notool/"):
                message = {"role": "assistant", "content": None, "tool_calls": [{
                    "index": 0, "id": f"call_{turn}", "type": "function",
                    "function": {"name": name, "arguments": json.dumps(arguments)}}]}
                finish = "tool_calls"

        base = {"id": "fake", "created": 1, "model": request["model"]}
        usage = {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
        if not request.get("stream"):
            choice = {"index": 0, "message": message, "finish_reason": finish}
            self.reply(json.dumps({**base, "object": "chat.completion", "choices": [choice], "usage": usage}).encode())
            return
        chunks = [{**base, "object": "chat.completion.chunk", "choices": [{"index": 0, "delta": delta, "finish_reason": reason}]}
                  for delta, reason in ((message, None), ({}, finish))]
        chunks.append({**base, "object": "chat.completion.chunk", "choices": [], "usage": usage})
        body = "".join(f"data: {json.dumps(c)}\n\n" for c in chunks) + "data: [DONE]\n\n"
        self.reply(body.encode(), "text/event-stream")


http.server.ThreadingHTTPServer(("0.0.0.0", 8000), Handler).serve_forever()
