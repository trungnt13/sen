"""Loopback host and session protocol shared by every scenario."""

import asyncio
import json
import re
import sys
import tempfile
from contextlib import asynccontextmanager
from pathlib import Path
from time import perf_counter_ns as clock

import grpc
import psutil

from workloads import Observe

ROOT = Path(__file__).resolve().parents[2]
PROTO = ROOT / "codex-rs/code-mode-protocol/src/grpc/codex.code_mode.v1.proto"
# Dots in the source filename are not Python module separators.
with tempfile.TemporaryDirectory() as directory:
    Path(directory, "eval_host.proto").write_bytes(PROTO.read_bytes())
    sys.path.insert(0, directory)
    try:
        pb, rpc = grpc.protos_and_services("eval_host.proto")
    finally:
        sys.path.pop(0)


def require(condition, message):
    if not condition:
        raise ValueError(message)


@asynccontextmanager
async def host(binary):
    args = ("sen-code-mode-host", "--listen", "grpc://127.0.0.1:0")
    io = dict(executable=binary, stdout=asyncio.subprocess.PIPE, env={})
    child = await asyncio.create_subprocess_exec(*args, **io)
    try:
        proc = psutil.Process(child.pid)
        line = await asyncio.wait_for(child.stdout.readline(), 15)
        match = re.fullmatch(rb"http://(127\.0\.0\.1:\d+)\r?\n", line)
        require(match, f"Bad host endpoint: {line!r}")
        options = [("grpc.enable_http_proxy", 0)]
        channel = grpc.aio.insecure_channel(match[1].decode(), options=options)
        async with channel:
            yield rpc.CodeModeHostStub(channel), proc
        require(child.returncode is None, "Host exited unexpectedly")
    finally:
        if child.returncode is None:
            child.kill()
        await child.wait()


async def together(jobs):
    async with asyncio.TaskGroup() as group:
        tasks = [group.create_task(job) for job in jobs]
    return [task.result() for task in tasks]


def matches(expected, actual):
    return expected == actual or json.loads(expected) == json.loads(actual)


class Session:
    async def open(self, stub, names):
        self.pending, self.closures, self.checks = {}, {}, {}
        self.seen, self.cancelled = set(), set()
        async with asyncio.timeout(15):
            mode = pb.OUTPUT_TRUNCATION_SERVER
            req = pb.OpenSessionRequest(output_truncation=mode)
            self.events = stub.OpenSession(req)
            opened = (await self.events.read()).opened
            self.sid = opened.session_id
            require(self.sid and opened.supports_catalog_revision, "Bad session")
            require(opened.output_truncation == mode, "Bad truncation mode")
            if names:
                req = pb.SubscribeToToolCallsRequest(session_id=self.sid)
                self.calls = stub.SubscribeToToolCalls(req)
                await self.calls.initial_metadata()
        if names is not None:
            names = names + [f"t{j}" for j in range(len(names), 100)]
        self.stub, self.catalog = stub, names
        return self

    async def close(self):
        req = pb.CloseSessionRequest(session_id=self.sid)
        await self.stub.CloseSession(req, timeout=15)

    def request(self, phase, defer):
        i = len(self.seen)
        prefix = "yield_control();" if defer and phase.callbacks else ""
        req = pb.ExecuteRequest(session_id=self.sid, execution_id=f"e{i}")
        req.tool_call_id, req.source = f"t{i}", f"{prefix}{phase.source}\n// {i}"
        req.yield_time_ms, req.max_output_tokens = 30000, 10000
        if self.catalog is not None and phase.name != "prime":
            req.catalog_revision = 1
            for name in self.catalog:
                item = req.enabled_tools.add(name=name, kind=pb.TOOL_KIND_FUNCTION)
                item.tool_name.name = name
                item.description = "description " * 80
            self.catalog = []
        return req

    async def receive(self, execution, cell, callbacks, offset=0):
        # Wait for the complete batch before replying in reverse arrival order.
        batch = []
        remaining = list(callbacks)
        while remaining:
            call = await self.calls.read()
            actual = call.session_id, call.execution_id, call.cell_id, call.sequence
            expected = self.sid, execution, cell, offset + len(batch) + 1
            require(call.invocation_id and actual == expected, "Bad tool call")
            for cb in remaining:
                if call.tool_name != pb.ToolName(name=cb.name):
                    continue
                if len(remaining) == 1 or matches(cb.arguments, call.input_json):
                    remaining.remove(cb)
                    batch.append((call, cb))
                    break
            else:
                raise ValueError("Unexpected tool name or arguments")
        return batch

    async def reply(self, batch):
        for call, cb in reversed(batch):
            req = pb.CompleteToolCallRequest(session_id=self.sid)
            req.invocation_id = call.invocation_id
            req.succeeded.output_json = cb.reply
            await self.stub.CompleteToolCall(req)

    async def drain(self):
        # Concurrent releases share an event stream. Match by ID, never by order.
        while self.closures or self.cancelled:
            event = await self.events.read()
            if event.HasField("tool_call_cancelled"):
                self.cancelled.remove(event.tool_call_cancelled.invocation_id)
            else:
                c = event.cell_closed
                actual = c.execution_id, c.final_tool_call_sequence
                require(self.closures.pop(c.cell_id) == actual, "Bad closure")

    def verify(self, name, result, values):
        items = list(result.content_items)
        expected = [pb.ContentItem(text={"text": v}) for v in values]
        ok = not result.completed.HasField("error_text") and items == expected
        kind, _, trial = name.partition("_")
        if kind == "throw":
            error = result.completed.error_text
            diagnostic = pb.ContentItem(text={"text": f"Script error:\n{error}"})
            thrown = error.partition("\n")[0] == "Error: eval-timer"
            self.checks[name] = thrown and items[-1:] == [diagnostic]
            self.checks[f"output_{trial}"] = items == expected + [diagnostic]
        elif kind == "read":
            self.checks[f"write_{trial}"] = ok
        elif not ok:
            raise ValueError(f"Wrong result for {name}: {result}")

    async def step(self, phase, *, park=False, barrier=None, wave=False, delay=0):
        name = phase.name
        if isinstance(phase, Observe):
            execution, cell, work, batch = self.pending[phase.target]
            start = clock()
            args = dict(session_id=self.sid, cell_id=cell, max_output_tokens=10000)
            if phase.action == "terminate":
                outcome = "terminated"
                response = await self.stub.Terminate(pb.TerminateRequest(**args))
                self.cancelled.update(c.invocation_id for c, _ in batch)
            else:
                poll = phase.action == "poll"
                outcome = "yielded" if poll else "completed"
                req = pb.WaitRequest(**args, wait_id=f"{execution}-{name}")
                req.yield_time_ms = 0 if poll else 30000
                waiting = self.stub.Wait(req)
                if not poll:
                    await self.reply(batch)
                response = await waiting
            result = response.live_cell
            wall = clock() - start
            if outcome != "yielded":
                del self.pending[phase.target]
        else:
            work = phase
            req = self.request(work, park)
            execution = req.execution_id
            outcome = "yielded" if park or work.expected is None else "completed"
            start = clock()
            stream = self.stub.Execute(req)
            admission = (await stream.read()).started
            cell = admission.cell_id
            require(cell and cell not in self.seen, "Missing or duplicate cell")
            require(admission.execution_id == execution, "Bad execution ID")
            batch = await self.receive(execution, cell, work.callbacks)
            if work.followup:
                # A dependent batch needs the first reply before it can be issued.
                await self.reply(batch)
                for call, cb in batch:
                    require(matches(cb.arguments, call.input_json), "Bad input")
                batch = await self.receive(execution, cell, work.followup, len(batch))
            if barrier:
                await barrier.wait()
            if delay:
                await asyncio.sleep(delay)
            if not park:
                await self.reply(batch)
            result = (await stream.read()).outcome
            require(await stream.read() is grpc.aio.EOF, "Extra execution event")
            wall = clock() - start
            self.seen.add(cell)
            if park:
                self.pending[name] = execution, cell, work, batch
            for call, cb in batch:
                require(matches(cb.arguments, call.input_json), "Bad input")

        valid = result.cell_id == cell and result.HasField(outcome)
        require(valid, f"Expected {outcome} for {name}")
        values = work.expected if outcome == "completed" else ()
        self.verify(name, result, (values,) if isinstance(values, str) else values)
        if outcome != "yielded":
            self.closures[cell] = execution, len(work.callbacks) + len(work.followup)
            if not wave:
                await self.drain()
        return dict(host_ns=result.code_mode_host_duration_ns, wall_ns=wall)
