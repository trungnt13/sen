"""Drive one fresh host with the checkout's wire protocol, not the CLI or a provider."""

import asyncio
import re
import sys
import tempfile
import time
from contextlib import asynccontextmanager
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
        self.checks = None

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

    async def step(self, phase, *, barrier=None, closures=None, delay=0):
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
            if barrier is not None:
                await barrier.wait()
            if delay:
                await asyncio.sleep(delay)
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
        if self.checks is not None:
            # Preserve both halves of each failing timer trial in the report.
            error = result.completed.error_text
            items = list(result.content_items)
            if phase.name.startswith("throw_"):
                diagnostic = pb.ContentItem(
                    text=pb.TextContent(text=f"Script error:\n{error}")
                )
                self.checks[phase.name] = error.partition("\n")[
                    0
                ] == "Error: eval-timer" and items[-1:] == [diagnostic]
                self.checks[phase.name.replace("throw_", "output_")] = (
                    items == expected + [diagnostic]
                )
            else:
                self.checks[phase.name.replace("read_", "write_")] = (
                    not result.completed.HasField("error_text") and items == expected
                )
        elif (
            result.completed.HasField("error_text")
            or list(result.content_items) != expected
        ):
            raise ValueError(f"Wrong result for {phase.name}: {result}")
        if closures is not None:
            closures[cell] = (original.execution_id, len(work.callbacks))
        elif outcome != "yielded":
            closed = (await self.events.read()).cell_closed
            if (
                closed.cell_id != cell
                or closed.execution_id != original.execution_id
                or closed.final_tool_call_sequence != len(work.callbacks)
            ):
                raise ValueError(f"Unexpected cell closure: {closed}")
        return {"host_ns": result.code_mode_host_duration_ns, "wall_ns": wall}


async def open_session(stub, names, targets):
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
        if names:
            calls = stub.SubscribeToToolCalls(
                pb.SubscribeToToolCallsRequest(session_id=sid)
            )
            await calls.initial_metadata()
        return Session(stub, events, calls, sid, names, targets)


async def close(session):
    await session.stub.CloseSession(
        pb.CloseSessionRequest(session_id=session.sid), timeout=15
    )


async def scale(first, phase, process, snapshots):
    # Keep every session stream alive, including the first one for the recovery measurement.
    active = [first]
    samples = []
    for count in (1, 8, 32, 33, phase.count):
        while len(samples) < count:
            if samples:
                active.append(await open_session(first.stub, None, set()))
            async with asyncio.timeout(15):
                samples.append(await active[-1].step(phase))
        await asyncio.sleep(0.65)
        if (
            any(s.events.done() for s in active)
            or len({s.sid for s in active}) != count
        ):
            raise ValueError("Lost an open session")
        snapshots[f"live_{count}"] = memory(process)
    for s in active[1:]:
        await close(s)
    await asyncio.sleep(0.65)
    if first.events.done():
        raise ValueError("Lost the first session during cooldown")
    snapshots["back_1"] = memory(process)
    return {"activate": samples}, []


async def sustained(first, phase, smoke):
    # Independent sessions, one host. No command completes until all four
    # invocations are outstanding. Time the batch, not a sum of overlapping RPCs.
    sessions = [first]
    for _ in range(3):
        sessions.append(await open_session(first.stub, first.names, set()))
    barrier = asyncio.Barrier(len(sessions))
    samples = {f"lane_{i}": [] for i in range(len(sessions))}
    cycles = []
    for _ in range(3 if smoke else phase.count):
        start = time.perf_counter_ns()
        async with asyncio.timeout(15):
            async with asyncio.TaskGroup() as group:
                batch = [
                    group.create_task(s.step(phase, barrier=barrier)) for s in sessions
                ]
        cycles.append(time.perf_counter_ns() - start)
        for lane, sample in zip(samples.values(), batch, strict=True):
            lane.append(sample.result())
    return samples, cycles, sessions[1:]


async def run_phases(session, phases, process, snapshots, smoke):
    cell_to_check = None
    samples = {p.name: [] for p in phases}
    cycles = []
    groups = [phases] if session.targets else [[p] for p in phases]
    for group in groups:
        first = group[0]
        if first.name in ("after_650ms", "after_32s"):
            delay = 0.65 if first.name == "after_650ms" else 32
            start = time.monotonic()
            await asyncio.sleep(delay)
            snapshots[f"idle_{delay}s"] = {
                "elapsed_s": time.monotonic() - start,
                **memory(process),
            }
        count = (
            min(3, first.count)
            if smoke and (session.targets or first.expected is not None)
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
            if session.targets:
                cycles.append(time.perf_counter_ns() - start)
        snapshots[group[-1].name] = memory(process)
    return samples, cycles, cell_to_check


@asynccontextmanager
async def running_host(binary):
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
        async with grpc.aio.insecure_channel(
            address, options=[("grpc.enable_http_proxy", 0)]
        ) as channel:
            stub = rpc.CodeModeHostStub(channel)
            yield stub, process
        if child.returncode is not None:
            raise RuntimeError(f"Host exited unexpectedly: {child.returncode}")
    finally:
        if child.returncode is None:
            child.kill()
        await child.wait()


async def measure(binary, case, smoke):
    async with running_host(binary) as (stub, process):
        snapshots = {}
        phases = CASES[case]
        if case == "lifecycle" and smoke:
            phases = phases[:-1]
        names = list(
            dict.fromkeys(
                c.name for p in phases if isinstance(p, Phase) for c in p.callbacks
            )
        )
        targets = {p.target for p in phases if isinstance(p, Observe)}
        if case in ("mixed", "arithmetic", "timer", "sessions", "lifecycle"):
            names = None
        session = await open_session(stub, names, targets)
        if case == "timer":
            session.checks = {}
        sid = session.sid
        snapshots["open"] = memory(process)
        others = []
        before = process.cpu_times()
        start = time.perf_counter_ns()
        if case == "sessions":
            samples, cycles = await scale(session, phases[0], process, snapshots)
        elif case == "sustained":
            samples, cycles, others = await sustained(session, phases[0], smoke)
            snapshots["sustained"] = memory(process)
        else:
            samples, cycles, cell_to_check = await run_phases(
                session, phases, process, snapshots, smoke
            )
        elapsed = time.perf_counter_ns() - start
        cpu = process.cpu_times()
        # Exclude deliberate open-session pauses, not first executions.
        for point in snapshots.values():
            elapsed -= round(point.get("elapsed_s", 0) * 1e9)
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
        for other in others:
            await close(other)
        await close(session)
        closed = time.monotonic()
        if case == "sessions":
            await asyncio.sleep(0.65)
            snapshots["closed"] = memory(process)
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

        return {
            "samples": samples,
            "checks": session.checks or {},
            "cycle_wall_ns": cycles,
            "memory": snapshots,
            "cpu_s": cpu.user + cpu.system - (before.user + before.system),
            "elapsed_ns": elapsed,
        }
