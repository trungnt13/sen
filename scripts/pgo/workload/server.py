"""Loopback model provider for offline PGO training: Responses over WebSocket or SSE, and System1."""

import asyncio
import json
import random
import re

from aiohttp import WSMsgType, web

MARKER = re.compile(r"\[\[pgo:([a-z0-9_]+):(\d+)\]\]")
# Characters per token; the provider reports usage from what it really received.
CHARS = 4
SUMMARY = "v1\n## User Profile\n- Works on synthetic parsers.\n## User preferences\n- Prefers short answers.\n## General Tips\n- Check totals.\n## What's in Memory\n- Fixture notes.\n"
CONSOLIDATE = (
    f"const summary = {json.dumps(SUMMARY)};\n"
    'const result = await tools.exec_command({cmd: "cat > memory_summary.md <<\'EOF\'\\n" + summary + "EOF\\necho consolidated"});\n'
    "text(result.output);"
)


class Thread:
    """One logical conversation: scripted turns, each a list of steps."""

    def __init__(self, key, turns, chunks, rng):
        self.key, self.turns, self.chunks, self.rng = key, turns, chunks, rng
        self.turn = self.step = -1
        self.context = self.cached = self.peak = 0
        self.expect = None
        self.last_call = None
        self.output = ""
        self.done = self.skipped = 0


def call(code):
    return {"type": "custom_tool_call", "name": "exec", "input": code}


def function(name, arguments, namespace=None):
    item = {"type": "function_call", "name": name, "arguments": json.dumps(arguments)}
    if namespace:
        item["namespace"] = namespace
    return item


def message(text, phase="final_answer"):
    return {
        "type": "message",
        "role": "assistant",
        "phase": phase,
        "content": [{"type": "output_text", "text": text}],
    }


def text_of(value):
    if isinstance(value, str):
        return value
    if isinstance(value, list):
        return "\n".join(map(text_of, value))
    if isinstance(value, dict):
        return "\n".join(text_of(v) for k, v in value.items() if k != "type")
    return ""


class Provider:
    def __init__(self, threads, *, websocket=True, deflate=True, faults=()):
        self.threads = {thread.key: thread for thread in threads}
        self.websocket, self.deflate = websocket, deflate
        self.faults = set(faults)
        self.by_response, self.by_cache_key = {}, {}
        self.errors, self.unexpected, self.requests = [], [], []
        self.counts = {}
        self.serial = 0
        self.holds = {}

    def count(self, name, amount=1):
        self.counts[name] = self.counts.get(name, 0) + amount

    def app(self):
        app = web.Application(client_max_size=1 << 30)
        app.router.add_get("/v1/responses", self.upgrade)
        app.router.add_post("/v1/responses", self.sse)
        app.router.add_post("/v1/systemone", self.system1)
        app.router.add_route("*", "/{path:.*}", self.other)
        return app

    async def other(self, request):
        self.unexpected.append(f"{request.method} {request.path}")
        return web.Response(status=404)

    async def system1(self, request):
        body = await request.json()
        offered = list(body["questions"]["reasoning_effort"]["criteria"])
        self.count("system1")
        # Mostly keep the effort stable and change it now and then, as real decisions do.
        choice = "high" if self.counts["system1"] % 7 == 0 else "medium"
        if choice not in offered:
            choice = offered[0]
        answer = {"type": "choice", "choice": choice}
        return web.json_response({"answers": {"reasoning_effort": answer}})

    async def upgrade(self, request):
        if not self.websocket:
            self.count("ws_refused")
            return web.Response(status=426)
        socket = web.WebSocketResponse(compress=self.deflate, max_msg_size=0)
        await socket.prepare(request)
        self.count("ws_connections")
        self.count("ws_deflate", int(bool(socket.compress)))
        async for frame in socket:
            if frame.type != WSMsgType.TEXT:
                break
            body = json.loads(frame.data)
            if body["type"] == "response.interrupt":  # It crossed our completion.
                await socket.send_str(self.accepted(body["response_id"]))
                continue
            if (hold := self.held(body)) and not await self.wait(socket, body, *hold):
                continue
            for event in await self.events(body, len(frame.data), "ws"):
                if event is None:
                    await asyncio.sleep(0)
                else:
                    await socket.send_str(event)
        return socket

    def accepted(self, response):
        self.count("interrupts")
        return json.dumps(
            {"type": "response.interrupt.accepted", "response_id": response}
        )

    def held(self, body):
        """Return the conversation and hold if the driver wants this response kept back."""
        if not self.holds or body.get("generate") is False:
            return None
        thread, turn = self.find(body)
        if thread is None:
            return None
        new = turn is not None and turn != thread.turn
        hold = self.holds.pop(
            (thread.key, turn if new else thread.turn, 0 if new else thread.step + 1),
            None,
        )
        return hold and (thread, hold)

    async def wait(self, socket, body, thread, hold):
        """Hold a response open. Return False if the client interrupts it."""
        self.serial += 1
        response = {"id": f"resp_{self.serial}"}
        await socket.send_str(
            json.dumps({"type": "response.created", "response": response})
        )
        hold.reached.set()
        async with asyncio.timeout(60):
            frame = await socket.receive()
        if frame.type != WSMsgType.TEXT:
            return False
        assert json.loads(frame.data)["type"] == "response.interrupt", frame.data[:200]
        self.by_response[response["id"]] = thread
        self.absorb(thread, body)
        await socket.send_str(self.accepted(response["id"]))
        await socket.send_str(self.completed(response, 0, 0, 0))
        return False

    async def sse(self, request):
        raw = await request.read()
        if "overload" in self.faults and self.counts.get("http", 0) == 3:
            self.faults.discard("overload")
            self.count("overloads")
            error = {"code": "server_is_overloaded", "message": "fixture"}
            return web.json_response(
                {"error": error}, status=503, headers={"Retry-After": "1"}
            )
        self.count("http")
        events = await self.events(json.loads(raw), len(raw), "http")
        response = web.StreamResponse(headers={"Content-Type": "text/event-stream"})
        await response.prepare(request)
        for index, event in enumerate(events):
            if event is None:
                await asyncio.sleep(0)
                continue
            data = f"data: {event}\n\n".encode()
            if index % 11 == 5:  # Split one record across writes now and then.
                await response.write(data[: len(data) // 2])
                await asyncio.sleep(0.001)
                data = data[len(data) // 2 :]
            await response.write(data)
        await response.write_eof()
        return response

    def find(self, body):
        """Return the conversation and whether this request starts a new turn."""
        previous = body.get("previous_response_id")
        known = self.by_response.get(previous) if previous else None
        for item in reversed(body["input"]):
            if item.get("type", "").endswith(("_call", "_output", "_tools")):
                continue
            if found := MARKER.findall(json.dumps(item)):
                key, turn = found[-1]
                return self.threads[key], int(turn)
        thread = known or self.by_cache_key.get(body.get("prompt_cache_key"))
        return thread, None

    def absorb(self, thread, body):
        for item in body["input"]:
            if item.get("call_id") == thread.last_call and item["type"].endswith(
                "_output"
            ):
                thread.output = text_of(item["output"])

    def job(self, body):
        """Serve SEN's own background work: memory extraction and consolidation."""
        schema = ((body.get("text") or {}).get("format") or {}).get("schema")
        if schema:
            self.count("memory_extractions")
            fields = schema["properties"]
            steps = [
                lambda _: (
                    [
                        message(
                            json.dumps(
                                {name: "- Synthetic summary." for name in fields}
                            )
                        )
                    ],
                    None,
                )
            ]
        elif body["model"] == "gpt-6.1-terra":
            self.count("memory_consolidations")
            steps = [
                lambda _: ([call(CONSOLIDATE)], "consolidated"),
                lambda _: ([message("Done.")], None),
            ]
        else:
            raise ValueError(
                f"No conversation for {json.dumps(body['input'][-1])[:300]}"
            )
        thread = Thread("memory", [steps], (18, 30, 8), random.Random(self.serial))
        return thread, 0

    async def events(self, body, size, transport):
        self.serial += 1
        response = {"id": f"resp_{self.serial}"}
        try:
            return await self.script(body, size, transport, response)
        except Exception as error:  # Surface script failures in the driver.
            self.errors.append(f"{type(error).__name__}: {error}")
            failed = {
                **response,
                "error": {"code": "invalid_prompt", "message": "fixture"},
            }
            return [json.dumps({"type": "response.failed", "response": failed})]

    async def script(self, body, size, transport, response):
        previous = body.get("previous_response_id")
        kinds = {item.get("type") for item in body["input"]}
        record = {
            "transport": transport,
            "bytes": size,
            "items": len(body["input"]),
            "delta": bool(previous),
            "warmup": body.get("generate") is False,
            "model": body["model"],
            "effort": (body.get("reasoning") or {}).get("effort"),
            "tier": body.get("service_tier"),
        }
        self.requests.append(record)
        if self.probe is not None:
            self.probe(body)
        if previous and previous not in self.by_response:
            raise ValueError("Unknown previous response")
        thread, turn = self.find(body)
        if thread is None and body.get("generate") is not False:
            thread, turn = self.job(body)
        created = json.dumps({"type": "response.created", "response": response})
        if body.get("generate") is False:
            self.count("warmups")
            self.by_response[response["id"]] = thread
            return [created, self.completed(response, 0, 0, 0)]
        self.absorb(thread, body)
        if "compaction_trigger" in kinds:
            self.count("compactions")
            thread.context = thread.cached = 0
            item = {"type": "compaction", "encrypted_content": "c" * 6000}
            return [
                created,
                *self.stream(thread, item),
                self.completed(response, size // CHARS, 0, 1500),
            ]
        self.by_response[response["id"]] = thread
        self.by_cache_key[body.get("prompt_cache_key")] = thread
        self.count("deltas" if previous else "full")
        if turn is not None and turn != thread.turn:
            thread.turn, thread.step = turn, -1
            thread.expect, thread.output = None, ""
        steps = thread.turns[thread.turn]
        repeat = "aborted before dispatch" in thread.output
        if thread.expect and thread.expect not in thread.output and not repeat:
            repeat = (
                getattr(steps[thread.step], "repeat", False)
                and "Still running" in thread.output
            )
            if not repeat:
                raise ValueError(
                    f"{thread.key} turn {thread.turn} step {thread.step} wanted {thread.expect!r}: "
                    f"{thread.output[-700:]!r}"
                )
        if not repeat:
            thread.step += 1
        if thread.step >= len(steps):
            raise ValueError(f"{thread.key} turn {thread.turn} ran past its script")
        items, thread.expect = steps[thread.step](thread)
        lines, written = [created], 0
        reasoning = 0
        if thread.rng.random() < 0.75:
            reasoning = thread.rng.choice((24, 24, 60, 213, 213, 700))
            blob = "".join(
                thread.rng.choices(
                    "abcdefghijklmnopqrstuvwxyzABCDEF0123456789",
                    k=thread.rng.choice((4836, 4836, 6100, 7756)),
                )
            )
            lines += self.stream(
                thread, {"type": "reasoning", "summary": [], "encrypted_content": blob}
            )
        for item in items:
            lines += self.stream(thread, item)
            written += len(
                item.get("input")
                or item.get("arguments")
                or text_of(item.get("content"))
            )
        thread.context = (thread.context if previous else 0) + size // CHARS
        thread.peak = max(thread.peak, thread.context)
        record.update(context=thread.context, cached=min(thread.cached, thread.context))
        output = written // CHARS + reasoning
        lines.append(
            self.completed(
                response,
                thread.context,
                min(thread.cached, thread.context),
                output,
                reasoning,
            )
        )
        thread.context += output
        thread.cached = thread.context
        if items[-1]["type"] == "message":
            thread.done += 1
        self.count("generations")
        return lines

    def completed(self, response, total, cached, output, reasoning=0):
        usage = {
            "input_tokens": total,
            "input_tokens_details": {"cached_tokens": cached},
            "output_tokens": output,
            "output_tokens_details": {"reasoning_tokens": reasoning},
            "total_tokens": total + output,
        }
        return json.dumps(
            {"type": "response.completed", "response": {**response, "usage": usage}}
        )

    def stream(self, thread, item):
        """Render one output item as added, deltas and done events."""
        self.serial += 1
        item = {"id": f"item_{self.serial}", "status": "completed", **item}
        base = {"item_id": item["id"], "output_index": 0}
        kind = item["type"]
        if kind == "custom_tool_call":
            field, body, event = (
                "input",
                item["input"],
                "response.custom_tool_call_input.delta",
            )
        elif kind == "function_call":
            field, body, event = (
                "arguments",
                item["arguments"],
                "response.function_call_arguments.delta",
            )
        elif kind == "message":
            field, body, event = (
                "content",
                item["content"][0]["text"],
                "response.output_text.delta",
            )
            base["content_index"] = 0
        else:
            field, body = None, ""
        if kind in ("custom_tool_call", "function_call"):
            item["call_id"] = thread.last_call = f"call_{self.serial}"
        empty = {**item, "status": "in_progress"}
        if field:
            empty[field] = [] if kind == "message" else ""
        yield json.dumps(
            {"type": "response.output_item.added", "output_index": 0, "item": empty}
        )
        start = index = 0
        while start < len(body):
            width = thread.chunks[index % len(thread.chunks)]
            yield json.dumps(
                {"type": event, **base, "delta": body[start : start + width]}
            )
            start, index = start + width, index + 1
            if index % 4 == 0:
                yield None
        yield json.dumps(
            {"type": "response.output_item.done", "output_index": 0, "item": item}
        )

    probe = None
