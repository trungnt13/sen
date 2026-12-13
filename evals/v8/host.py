"""Drive one fresh host with the checkout's wire protocol, not the CLI or a provider."""

import asyncio
import re
import sys
import tempfile
import time
from pathlib import Path

import grpc
import psutil

from workloads import CASES, Observe, Phase

PROTO = (
    Path(__file__).resolve().parents[2]
    / "codex-rs/code-mode-protocol/src/grpc/codex.code_mode.v1.proto"
)
# Dots in the source filename are not Python module separators.
with tempfile.TemporaryDirectory() as directory:
    Path(directory, "eval_host.proto").write_bytes(PROTO.read_bytes())
    sys.path.insert(0, directory)
    try:
        pb, rpc = grpc.protos_and_services("eval_host.proto")
    finally:
        sys.path.pop(0)


def memory(process):
    snapshot = {"threads": process.num_threads()}
    if sys.platform != "linux":
        return {**snapshot, "rss_bytes": process.memory_info().rss}
    # Read before teardown. wait4's maximum can include the launcher before exec.
    fields = dict(
        re.findall(
            r"^(\w+):\s+(\d+) kB$",
            Path(f"/proc/{process.pid}/status").read_text(),
            re.M,
        )
    )
    return snapshot | {
        key: int(fields[field]) * 1024
        for key, field in (
            ("rss_bytes", "VmRSS"),
            ("peak_bytes", "VmHWM"),
            ("anon_bytes", "RssAnon"),
            ("file_bytes", "RssFile"),
        )
    }


async def receive(calls, request, cell, callbacks):
    # No replies until the whole batch arrives. Order may differ from JS order.
    batch = []
    remaining = list(callbacks)
    for sequence in range(1, len(callbacks) + 1):
        call = await calls.read()
        if (
            call.session_id != request.session_id
            or call.execution_id != request.execution_id
            or call.cell_id != cell
            or not call.invocation_id
            or call.sequence != sequence
        ):
            raise ValueError("Unexpected tool invocation")
        match = next(
            (
                c
                for c in remaining
                if call.tool_name == pb.ToolName(name=c.name)
                and (len(remaining) == 1 or c.matches(call.input_json))
            ),
            None,
        )
        if match is None:
            raise ValueError("Unexpected tool name or arguments")
        remaining.remove(match)
        batch.append((call, match))
    return batch


async def reply(stub, batch):
    for call, callback in reversed(batch):
        await stub.CompleteToolCall(
            pb.CompleteToolCallRequest(
                session_id=call.session_id,
                invocation_id=call.invocation_id,
                succeeded=pb.ToolCallSucceeded(output_json=callback.reply),
            )
        )


class Session:
    def __init__(self, stub, events, calls, sid, names, targets):
        self.stub, self.events, self.calls = stub, events, calls
        self.sid, self.names, self.targets = sid, names, targets
        self.pending = {}
        self.seen = set()
        self.installed = False

    def request(self, phase, defer):
        source = phase.source
        if defer and phase.callbacks:
            source = "yield_control();" + source
        index = len(self.seen)
        request = pb.ExecuteRequest(
            session_id=self.sid,
            execution_id=f"e{index}",
            tool_call_id=f"t{index}",
            source=f"{source}\n// {index}",
            yield_time_ms=30000,
            max_output_tokens=10000,
        )
        if self.names is not None and phase.name != "prime":
            request.catalog_revision = 1
            if not self.installed:
                for j in range(100):
                    name = self.names[j] if j < len(self.names) else f"t{j}"
                    request.enabled_tools.add(
                        name=name,
                        tool_name=pb.ToolName(name=name),
                        kind=pb.TOOL_KIND_FUNCTION,
                        description="description " * 80,
                    )
                self.installed = True
        return request

    async def step(self, phase):
        if isinstance(phase, Observe):
            original, cell, work, batch = self.pending[phase.target]
            outcome = {
                "poll": "yielded",
                "terminate": "terminated",
                "wait": "completed",
            }[phase.action]
            start = time.perf_counter_ns()
            # Keep the callback blocked through polls. On the final Wait, start
            # both RPCs; only the full cycle clock spans both sides of the yield.
            if phase.action == "terminate":
                response = await self.stub.Terminate(
                    pb.TerminateRequest(
                        session_id=original.session_id,
                        cell_id=cell,
                        max_output_tokens=10000,
                    )
                )
            else:
                waiting = self.stub.Wait(
                    pb.WaitRequest(
                        session_id=original.session_id,
                        cell_id=cell,
                        wait_id=f"{original.execution_id}-{phase.name}",
                        yield_time_ms=0 if phase.action == "poll" else 30000,
                        max_output_tokens=10000,
                    )
                )
                if phase.action == "wait":
                    await reply(self.stub, batch)
                response = await waiting
            result = response.live_cell
            wall = time.perf_counter_ns() - start
            if outcome != "yielded":
                del self.pending[phase.target]
        else:
            work = phase
            defer = phase.name in self.targets
            original = self.request(phase, defer)
            outcome = "yielded" if defer or phase.expected is None else "completed"
            start = time.perf_counter_ns()
            stream = self.stub.Execute(original)
            admission = (await stream.read()).started
            cell = admission.cell_id
            if (
                not cell
                or admission.execution_id != original.execution_id
                or cell in self.seen
            ):
                raise ValueError(f"Bad admission: {admission}")
            batch = await receive(self.calls, original, cell, phase.callbacks)
            if not defer:
                await reply(self.stub, batch)
            result = (await stream.read()).outcome
            if await stream.read() is not grpc.aio.EOF:
                raise ValueError("Unexpected extra execution event")
            wall = time.perf_counter_ns() - start
            self.seen.add(cell)
            if defer:
                self.pending[phase.name] = (original, cell, phase, batch)
            for call, callback in batch:
                if not callback.matches(call.input_json):
                    raise ValueError("Wrong tool arguments")

        if result.cell_id != cell or not result.HasField(outcome):
            raise ValueError(f"Expected {outcome} for {phase.name}: {result}")
        texts = ()
        if outcome == "completed":
            texts = (
                (work.expected,) if isinstance(work.expected, str) else work.expected
            )
        expected = [pb.ContentItem(text=pb.TextContent(text=t)) for t in texts]
        if (
            result.completed.HasField("error_text")
            or list(result.content_items) != expected
        ):
            raise ValueError(f"Wrong result for {phase.name}: {result}")
        if outcome != "yielded":
            closed = (await self.events.read()).cell_closed
            if (
                closed.cell_id != cell
                or closed.execution_id != original.execution_id
                or closed.final_tool_call_sequence != len(work.callbacks)
            ):
                raise ValueError(f"Unexpected cell closure: {closed}")
        return {"host_ns": result.code_mode_host_duration_ns, "wall_ns": wall}


async def measure(binary, case, smoke):
    child = await asyncio.create_subprocess_exec(
        "sen-code-mode-host",
        "--listen",
        "grpc://127.0.0.1:0",
        executable=binary,
        stdout=asyncio.subprocess.PIPE,
        env={},
    )
    try:
        process = psutil.Process(child.pid)
        async with asyncio.timeout(15):
            line = await child.stdout.readline()
        match = re.fullmatch(rb"http://(127\.0\.0\.1:\d+)\r?\n", line)
        if not match:
            raise ValueError(f"Bad host endpoint from {binary}: {line!r}")
        address = match[1].decode()
        snapshots = {}
        async with grpc.aio.insecure_channel(
            address, options=[("grpc.enable_http_proxy", 0)]
        ) as channel:
            stub = rpc.CodeModeHostStub(channel)
            async with asyncio.timeout(15):
                events = stub.OpenSession(
                    pb.OpenSessionRequest(output_truncation=pb.OUTPUT_TRUNCATION_SERVER)
                )
                opened = (await events.read()).opened
                sid = opened.session_id
                if (
                    not sid
                    or not opened.supports_catalog_revision
                    or opened.output_truncation != pb.OUTPUT_TRUNCATION_SERVER
                ):
                    raise ValueError("Incompatible session capabilities")
                calls = None
                phases = CASES[case]
                names = list(
                    dict.fromkeys(
                        c.name
                        for p in phases
                        if isinstance(p, Phase)
                        for c in p.callbacks
                    )
                )
                if names:
                    calls = stub.SubscribeToToolCalls(
                        pb.SubscribeToToolCallsRequest(session_id=sid)
                    )
                    await calls.initial_metadata()
            targets = {p.target for p in phases if isinstance(p, Observe)}
            session = Session(
                stub, events, calls, sid, None if case == "mixed" else names, targets
            )
            snapshots["open"] = memory(process)
            samples = {p.name: [] for p in phases}
            cycles = []
            groups = [phases] if targets else [[p] for p in phases]
            for group in groups:
                first = group[0]
                count = (
                    min(3, first.count)
                    if smoke and (targets or first.expected is not None)
                    else first.count
                )
                for i in range(count):
                    start = time.perf_counter_ns()
                    for phase in group:
                        async with asyncio.timeout(15):
                            sample = await session.step(phase)
                        samples[phase.name].append(sample)
                        if phase.name == "allocate" and i == count - 1:
                            cell_to_check = session.pending[phase.name][1]
                            snapshots["allocate"] = memory(process)
                    if session.pending:
                        raise ValueError("Unobserved cell at cycle boundary")
                    if targets:
                        cycles.append(time.perf_counter_ns() - start)
                snapshots[group[-1].name] = memory(process)
            cpu = process.cpu_times()
            if case == "terminate":
                retired = await stub.Wait(
                    pb.WaitRequest(
                        session_id=sid, cell_id=cell_to_check, wait_id="retired"
                    ),
                    timeout=15,
                )
                if retired.missing_cell.cell_id != cell_to_check:
                    raise ValueError("Terminated cell is still live")
                await asyncio.sleep(0.5)
                snapshots["retired"] = memory(process)
            await stub.CloseSession(pb.CloseSessionRequest(session_id=sid), timeout=15)
            closed = time.monotonic()
        if case == "mixed":
            delays = [0.5] if smoke else [0.5, 32]
            for delay in delays:
                await asyncio.sleep(max(0, closed + delay - time.monotonic()))
                snapshots[f"idle_{delay}s"] = {
                    "elapsed_s": time.monotonic() - closed,
                    **memory(process),
                }
                if sys.platform == "linux":
                    snapshots[f"idle_{delay}s"]["exec_bytes"] = sum(
                        entry.rss
                        for entry in process.memory_maps(grouped=False)
                        if "x" in entry.perms and entry.path.startswith("/")
                    )
        if child.returncode is not None:
            raise RuntimeError(f"Host exited unexpectedly: {child.returncode}")
        return {
            "samples": samples,
            "cycle_wall_ns": cycles,
            "memory": snapshots,
            "cpu_s": cpu.user + cpu.system,
        }
    finally:
        if child.returncode is None:
            child.kill()
        await child.wait()
