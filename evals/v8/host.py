"""Drive one fresh host with the checkout's wire protocol, not the CLI or a provider."""

import asyncio
import re
import sys
import tempfile
import time
from pathlib import Path

import grpc
import psutil

from workloads import CASES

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


async def execute(stub, events, calls, request, phase, held):
    start = time.perf_counter_ns()
    stream = stub.Execute(request)
    admission = (await stream.read()).started
    if not admission.cell_id or admission.execution_id != request.execution_id:
        raise ValueError(f"Bad admission: {admission}")
    # Admit the entire batch before replying: a serialized implementation must
    # not pass the parallel case. Dispatch order need not match source order.
    batch = []
    remaining = list(phase.callbacks)
    for sequence in range(1, len(phase.callbacks) + 1):
        call = await calls.read()
        if (
            call.session_id != request.session_id
            or call.execution_id != request.execution_id
            or call.cell_id != admission.cell_id
            or call.tool_name != pb.ToolName(name=phase.tool_name)
            or call.sequence != sequence
        ):
            raise ValueError("Unexpected tool invocation")
        if len(remaining) > 1:
            match = next((c for c in remaining if c.matches(call.input_json)), None)
            if match is None:
                raise ValueError("Unexpected parallel tool arguments")
            remaining.remove(match)
        else:
            match = remaining.pop()
        batch.append((call, match))
    for call, callback in reversed(batch):
        await stub.CompleteToolCall(
            pb.CompleteToolCallRequest(
                session_id=request.session_id,
                invocation_id=call.invocation_id,
                succeeded=pb.ToolCallSucceeded(output_json=callback.reply),
            )
        )
    result = (await stream.read()).outcome
    if await stream.read() is not grpc.aio.EOF:
        raise ValueError("Unexpected extra execution event")
    wall = time.perf_counter_ns() - start

    if result.cell_id != admission.cell_id or result.cell_id in held:
        raise ValueError("Invalid cell identity")
    if phase.expected is None:
        if not result.HasField("yielded") or result.content_items:
            raise ValueError(f"Expected a pending cell: {result}")
        held.add(result.cell_id)
    else:
        texts = (phase.expected,) if isinstance(phase.expected, str) else phase.expected
        expected = [pb.ContentItem(text=pb.TextContent(text=t)) for t in texts]
        if (
            not result.HasField("completed")
            or result.completed.HasField("error_text")
            or list(result.content_items) != expected
        ):
            raise ValueError(f"Wrong result for {phase.name}: {result}")
        closed = (await events.read()).cell_closed
        if (
            closed.cell_id != result.cell_id
            or closed.execution_id != request.execution_id
            or closed.final_tool_call_sequence != len(phase.callbacks)
        ):
            raise ValueError(f"Unexpected cell closure: {closed}")
    # Validate large single-call arguments outside the measured interval.
    for call, callback in batch:
        if not callback.matches(call.input_json):
            raise ValueError("Wrong tool arguments")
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
        samples = {}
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
                if any(phase.callbacks for phase in CASES[case]):
                    calls = stub.SubscribeToToolCalls(
                        pb.SubscribeToToolCallsRequest(session_id=sid)
                    )
                    await calls.initial_metadata()
            held = set()
            snapshots["open"] = memory(process)
            index = 0
            for phase in CASES[case]:
                samples[phase.name] = []
                count = (
                    min(3, phase.count)
                    if smoke and phase.expected is not None
                    else phase.count
                )
                for _ in range(count):
                    request = pb.ExecuteRequest(
                        session_id=sid,
                        execution_id=f"e{index}",
                        tool_call_id=f"t{index}",
                        source=f"{phase.source}\n// {index}",
                        yield_time_ms=30000,
                        max_output_tokens=10000,
                    )
                    if case != "mixed" and phase.name != "prime":
                        request.catalog_revision = 1
                        if not samples[phase.name]:
                            for i in range(100):
                                name = phase.tool_name if i == 0 else f"t{i}"
                                request.enabled_tools.add(
                                    name=name,
                                    tool_name=pb.ToolName(name=name),
                                    kind=pb.TOOL_KIND_FUNCTION,
                                    description="description " * 80,
                                )
                    async with asyncio.timeout(15):
                        sample = await execute(
                            stub, events, calls, request, phase, held
                        )
                    samples[phase.name].append(sample)
                    index += 1
                snapshots[phase.name] = memory(process)
            cpu = process.cpu_times()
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
        return {"samples": samples, "memory": snapshots, "cpu_s": cpu.user + cpu.system}
    finally:
        if child.returncode is None:
            child.kill()
        await child.wait()
