"""Loopback model provider for offline PGO training: Responses over WebSocket, and System1."""

import asyncio
import json
import re

from aiohttp import WSMsgType, web

MARKER = re.compile(r"\[\[pgo:([a-z0-9_]+):(\d+)\]\]")


class Thread:
    """One logical conversation: scripted turns, each a list of steps."""

    def __init__(self, key, turns):
        self.key, self.turns = key, turns
        self.turn = self.step = -1
        self.expect = None
        self.last_call = None
        self.last_response = None
        self.output = ""
        self.done = 0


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


class Provider:
    def __init__(self, threads):
        self.threads = {thread.key: thread for thread in threads}
        self.by_response, self.by_cache_key = {}, {}
        self.errors, self.unexpected = [], []
        self.serial = 0

    def app(self):
        app = web.Application(client_max_size=1 << 30)
        app.router.add_get("/v1/responses", self.upgrade)
        app.router.add_post("/v1/systemone", self.system1)
        app.router.add_route("*", "/{path:.*}", self.other)
        return app

    async def other(self, request):
        self.unexpected.append(f"{request.method} {request.path}")
        return web.Response(status=404)

    async def system1(self, request):
        body = await request.json()
        offered = list(body["questions"]["reasoning_effort"]["criteria"])
        choice = "medium"
        if choice not in offered:
            choice = offered[0]
        answer = {"type": "choice", "choice": choice}
        return web.json_response({"answers": {"reasoning_effort": answer}})

    async def upgrade(self, request):
        socket = web.WebSocketResponse(max_msg_size=0)
        await socket.prepare(request)
        async for frame in socket:
            if frame.type != WSMsgType.TEXT:
                break
            body = json.loads(frame.data)
            for event in self.events(body):
                if event is None:
                    await asyncio.sleep(0)
                else:
                    await socket.send_str(event)
        return socket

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
        thread.output = ""
        for item in body["input"]:
            if item.get("call_id") == thread.last_call and item["type"].endswith(
                "_output"
            ):
                output = item["output"]
                if isinstance(output, list):
                    output = "\n".join(part.get("text", "") for part in output)
                thread.output = output
                return
            # A reset replaces the tool result with a fresh context-window message.
            if "Previous context window id:" in str(item.get("content")):
                thread.output = str(item["content"])

    def events(self, body):
        self.serial += 1
        response = {"id": f"resp_{self.serial}"}
        try:
            return self.script(body, response)
        except Exception as error:  # Surface script failures in the driver.
            self.errors.append(f"{type(error).__name__}: {error}")
            failed = {
                **response,
                "error": {"code": "invalid_prompt", "message": "fixture"},
            }
            return [json.dumps({"type": "response.failed", "response": failed})]

    def script(self, body, response):
        previous = body.get("previous_response_id")
        if previous and previous not in self.by_response:
            raise ValueError("Unknown previous response")
        thread, turn = self.find(body)
        created = json.dumps({"type": "response.created", "response": response})
        if body.get("generate") is False:
            self.by_response[response["id"]] = thread
            return [created, self.completed(response)]
        self.absorb(thread, body)
        self.by_response[response["id"]] = thread
        self.by_cache_key[body.get("prompt_cache_key")] = thread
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
        lines = [created]
        if thread.key == "sampling":
            if thread.last_call and previous != thread.last_response:
                raise ValueError("Sampling lost its WebSocket continuation")
            thread.last_response = response["id"]
            output_tokens = 1 if thread.turn == 0 else 150
            response["usage"] = {
                "input_tokens": 1000,
                "output_tokens": output_tokens,
                "total_tokens": 1000 + output_tokens,
            }
        else:
            reasoning = {
                "type": "reasoning",
                "summary": [],
                "encrypted_content": "abcd" * 1200,
            }
            lines.extend(self.stream(thread, reasoning))
        for item in items:
            lines.extend(self.stream(thread, item))
        lines.append(self.completed(response))
        if items[-1]["type"] == "message":
            thread.done += 1
        return lines

    def completed(self, response):
        return json.dumps({"type": "response.completed", "response": response})

    def stream(self, thread, item):
        """Render one output item as added, deltas and done events."""
        self.serial += 1
        item = {"id": f"item_{self.serial}", "status": "completed", **item}
        base = {"item_id": item["id"], "output_index": 0}
        kind = item["type"]
        field, body = None, ""
        if kind == "message":
            field, body = "content", item["content"][0]["text"]
            event = "response.output_text.delta"
            base["content_index"] = 0
        if kind in ("custom_tool_call", "function_call"):
            field = "input" if kind == "custom_tool_call" else "arguments"
            body = item[field]
            event = f"response.{kind}_{field}.delta"
            item["call_id"] = thread.last_call = f"call_{self.serial}"
        empty = {**item, "status": "in_progress"}
        if field:
            empty[field] = [] if kind == "message" else ""
        yield json.dumps(
            {"type": "response.output_item.added", "output_index": 0, "item": empty}
        )
        start = index = 0
        while start < len(body):
            width = 4 if thread.key == "sampling" else (11, 6, 25, 16)[index % 4]
            yield json.dumps(
                {"type": event, **base, "delta": body[start : start + width]}
            )
            start, index = start + width, index + 1
            if index % 4 == 0:
                yield None
        yield json.dumps(
            {"type": "response.output_item.done", "output_index": 0, "item": item}
        )
