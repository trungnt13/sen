"""Synthetic loopback Responses fixture shared by measurement and training."""

import http.server
import itertools
import json
import re
import threading
from collections import Counter
from contextlib import contextmanager, suppress

CODE = """const r = await tools.exec_command({cmd: "printf rss-shell-ok", login: false});
if (r.exit_code !== 0 || !r.output.includes("rss-shell-ok")) throw new Error(JSON.stringify(r));
text("rss-code-ok");"""


class Responses(http.server.ThreadingHTTPServer):
    def __init__(self):
        super().__init__(("127.0.0.1", 0), Handler)
        self.calls = Counter()
        self.request_ids = itertools.count(1)
        self.entered, self.release = threading.Event(), threading.Event()
        self.errors = []
        self.release.set()

    def reply(self, request):
        inputs = request["input"]
        marker = next(
            (
                match[0]
                for item in reversed(inputs)
                if item.get("role") == "user"
                for part in item["content"]
                if (match := re.search(r"BENCH_[A-Z0-9_]+", part.get("text", "")))
            ),
            None,
        )
        if marker is None:
            marker = next(
                (
                    match[0]
                    for item in reversed(inputs)
                    for part in item.get("content", [])
                    if isinstance(part, dict)
                    if (match := re.search(r"BENCH_CHILD_[12]", part.get("text", "")))
                ),
                None,
            )
        if marker is None:
            raise ValueError("Missing fixture marker")
        outputs = {
            item.get("call_id"): item.get("output")
            for item in inputs
            if item.get("type", "").endswith(
                ("tool_call_output", "function_call_output")
            )
        }
        if marker.startswith("BENCH_TOOL_"):
            if marker not in outputs:
                assert any(
                    t.get("type") == "custom" and t.get("name") == "exec"
                    for t in request["tools"]
                )
                return [
                    {
                        "type": "custom_tool_call",
                        "name": "exec",
                        "call_id": marker,
                        "input": CODE,
                    }
                ]
            assert "rss-code-ok" in json.dumps(outputs[marker]), outputs[marker]
            self.calls["code"] += 1
        elif marker == "BENCH_SPAWN":
            namespace = next(
                t["name"]
                for t in request["tools"]
                if t.get("type") == "namespace"
                and any(s.get("name") == "spawn_agent" for s in t["tools"])
            )
            calls = []
            for i in (1, 2):
                name, call = f"rss_child_{i}", f"rss-spawn-{i}"
                if call in outputs:
                    assert name in json.dumps(outputs[call]), outputs[call]
                else:
                    args = {
                        "message": f"BENCH_CHILD_{i}",
                        "task_name": name,
                        "agent_type": "default",
                        "fork_turns": "none",
                    }
                    calls.append(
                        {
                            "type": "function_call",
                            "namespace": namespace,
                            "name": "spawn_agent",
                            "call_id": call,
                            "arguments": json.dumps(args),
                        }
                    )
            if calls:
                return calls
        elif marker.startswith("BENCH_CHILD_"):
            self.calls[marker] += 1
        elif marker == "BENCH_EXEC":
            self.entered.set()
            if not self.release.wait(40):
                raise TimeoutError("exec snapshot did not release its request")
        text = "rss-ready"
        if marker.startswith("BENCH_LONG_"):
            text += " deterministic synthetic assistant history." * 1536
        if marker == "BENCH_TUI" and not any(
            item.get("role") == "user"
            and any(p.get("text") == marker for p in item["content"])
            for item in inputs
        ):
            text = '{"title":"Synthetic RSS turn"}'
        return [
            {
                "type": "message",
                "role": "assistant",
                "id": f"rss-{marker}",
                "phase": "final_answer",
                "content": [{"type": "output_text", "text": text}],
            }
        ]


class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        try:
            assert self.path == "/v1/responses" and "Authorization" not in self.headers
            data = self.rfile.read(int(self.headers["Content-Length"]))
            request_id = next(self.server.request_ids)
            self.server.calls["requests"] += 1
            items = self.server.reply(json.loads(data))
            usage = {
                "input_tokens": 2000,
                "input_tokens_details": {"cached_tokens": 0},
                "output_tokens": 100,
                "output_tokens_details": {"reasoning_tokens": 0},
                "total_tokens": 2100,
            }
            response = {"id": f"rss-{request_id}", "usage": usage}
            events = [
                {"type": "response.created", "response": response},
                *(
                    {"type": "response.output_item.done", "item": item}
                    for item in items
                ),
                {"type": "response.completed", "response": response},
            ]
            body = "".join(
                f"data: {json.dumps(event)}\n\n" for event in events
            ).encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
        except (
            AssertionError,
            KeyError,
            OSError,
            StopIteration,
            TypeError,
            ValueError,
        ) as exc:
            self.server.errors.append(repr(exc))
            with suppress(OSError):
                self.send_error(400)


@contextmanager
def responses():
    with Responses() as server:
        thread = threading.Thread(
            target=server.serve_forever, kwargs={"poll_interval": 0.05}
        )
        thread.start()
        try:
            yield server
            if server.errors:
                raise RuntimeError(f"Responses fixture: {server.errors}")
        finally:
            server.release.set()
            server.shutdown()
            thread.join()
