"""Synthetic multi-session workloads. One fresh host set per sweep point."""

import asyncio
import sys
import time
from contextlib import AsyncExitStack
from dataclasses import replace
from pathlib import Path
from random import Random

from host import close, memory, open_session, running_host
from workloads import CASES, COMMAND, LOOKUP, Callback, Observe, Phase, command_case

SWEEPS = {
    "agent_swarm": (8, 16, 32),
    "pool_cliff": (1, 2, 3, 4, 5, 8, 16, 32, 64),
    "parallel_cliff": (1, 2, 4, 5, 8, 16),
    "noisy_neighbor": ("quiet", "busy"),
    "parked_swarm": (16,),
    "resume_storm": (16,),
    "agent_churn": (10,),
    "mixed_swarm": (16,),
    "gc_cliff": (
        "256k",
        "511k",
        "512k",
        "513k",
        "1024k",
        "1m",
        "2m",
        "4m",
        "16m",
        "24m",
        "32m",
    ),
    "gc_collision": (8,),
    "cancel_storm": (16,),
    "session_isolation": (16,),
    "long_soak": (8,),
    "multi_host": (1, 2, 4, 8),
}

SOAK_INTERVAL_MS = 250
NAMES = ["exec_command", "write_stdin", "tool_search", "t0"]
WAVES = {"parked_swarm", "resume_storm", "parallel_cliff", "cancel_storm"}
CPU = next(p for p in CASES["arithmetic"] if p.name == "module_add_20m")
MIX = (
    COMMAND,
    COMMAND,
    LOOKUP,
    CASES["poll"][0],
    CASES["search_parallel"][0],
    CASES["command_tail"][0],
    CASES["rows"][0],
    CASES["parallel"][0],
    CASES["loop"][0],
)


def allocation(size):
    # Input bytes, not a claim about V8's internal heap or GC decisions.
    n = int(size[:-1])
    if size.endswith("k"):
        length = n * 1024
        cb = Callback(b'"' + b"x" * length + b'"')
        return Phase(
            "external",
            1,
            'const s=await tools.t0({});text(s.length+":"+s.at(-1))',
            f"{length}:x",
            (cb,),
        )
    length = n * 1024 * 1024 // 8
    return Phase(
        "array",
        1,
        f"const a=new Array({length}).fill(0.5);text(a.length+a.at(-1))",
        f"{length}.5",
    )


async def together(jobs):
    async with asyncio.TaskGroup() as group:
        for job in jobs:
            group.create_task(job)


async def finish_wave(session, closures, cancelled):
    # Several Wait and Terminate calls share one event stream. Match closures
    # by identity rather than assuming they arrive in request order.
    while closures or cancelled:
        event = await session.events.read()
        if event.HasField("tool_call_cancelled"):
            cancelled.remove(event.tool_call_cancelled.invocation_id)
        else:
            c = event.cell_closed
            if closures.pop(c.cell_id) != (c.execution_id, c.final_tool_call_sequence):
                raise ValueError("Mismatched cell closure")
    if session.pending:
        raise ValueError("Pending cells after wave")


def wave_plan(case, sessions, width):
    jobs = []
    for lane, session in enumerate(sessions):
        for slot in range(width):
            key = f"job_{slot}"
            session.targets.add(key)
            phase = command_case(key, 56, label=f"agent{lane:02}_{slot:02}")
            if case == "parallel_cliff":
                phase = replace(
                    phase,
                    source=phase.source + ";" + CASES["loop"][0].source,
                    expected=(phase.expected, "499999500000"),
                )
            jobs.append((lane, slot, session, phase))

    return jobs


async def waves(case, sessions, jobs, rounds, samples, snapshot):
    width = len(jobs) // len(sessions)

    # Each session reads its callback stream serially; no response is sent
    # until all width × sessions invocations are outstanding.
    admission = {}

    async def park(lane, session):
        for slot in range(width):
            result = await session.step(jobs[lane * width + slot][3])
            admission[lane, slot] = result["wall_ns"]

    for turn in range(rounds):
        async with asyncio.timeout(60):
            await together(park(i, s) for i, s in enumerate(sessions))
            if turn == 0:
                snapshot("parked")
            if case == "parked_swarm":
                await asyncio.sleep(0.65)
                snapshot("held")
            expected = [({}, set()) for _ in sessions]
            start = time.perf_counter_ns()

            async def release(lane, slot, session, phase):
                closures, cancelled = expected[lane]
                action = "wait"
                if case == "cancel_storm" and (slot + turn // 2) % 2 == 0:
                    action = "terminate"
                    batch = session.pending[phase.name][3]
                    cancelled.update(c.invocation_id for c, _ in batch)
                result = await session.step(
                    Observe(action, phase.name, action), closures=closures
                )
                samples.append(
                    dict(
                        lane=lane,
                        slot=slot,
                        op=action,
                        park_ns=admission[lane, slot],
                        wall_ns=time.perf_counter_ns() - start,
                        host_ns=result["host_ns"],
                    )
                )

            order = reversed(jobs) if turn % 2 == 0 else jobs
            await together(release(*job) for job in order)
            await together(
                finish_wave(s, *e) for s, e in zip(sessions, expected, strict=True)
            )


def fixtures(case, size, sessions):
    if case in WAVES:
        return wave_plan(case, sessions, size if case == "parallel_cliff" else 4)
    if case == "gc_cliff":
        return [allocation(size)]
    if case == "gc_collision":
        return [allocation("513k"), allocation("2m")]
    if case == "session_isolation":
        calls = []
        for i in range(len(sessions)):
            phase = command_case("owner", 56, label=f"lane{i:02}")
            guard = f'if(load("owner")!=={i}||"dirty" in globalThis)throw Error("isolation");globalThis.dirty=true;'
            calls.append(replace(phase, source=guard + phase.source))
        return calls
    return []


async def lanes(case, size, sessions, samples, smoke, plan, start, soak_seconds):
    n = len(sessions)
    collision = asyncio.Barrier(n)

    async def lane(i):
        s = sessions[i]
        rng = Random(1701 + i)
        count = 64
        if case == "noisy_neighbor":
            count = 24 if i == 0 else 120
        elif case == "long_soak":
            count = soak_seconds * 1000 // SOAK_INTERVAL_MS
        elif case in ("gc_cliff", "gc_collision"):
            count = 32
        if smoke:
            count = 4
        for j in range(count):
            if case == "noisy_neighbor" and not i and size == "quiet":
                return
            phase = COMMAND
            delay = 0
            due = None
            if case == "noisy_neighbor":
                phase = COMMAND if i else CPU
                due = start + j * (5_000_000 if i else 25_000_000)
            elif case in ("mixed_swarm", "long_soak"):
                phase = rng.choice(MIX)
                delay = rng.choice((0, 0.001, 0.005))
                if case == "long_soak":
                    due = (
                        start + (j * SOAK_INTERVAL_MS + rng.randrange(200)) * 1_000_000
                    )
                elif j % 8 == 0:
                    await asyncio.sleep(rng.random() * 0.02)
            elif case == "session_isolation":
                phase = plan[i]
            elif case == "gc_collision":
                phase = plan[j % 2]
                await collision.wait()
            elif case == "gc_cliff":
                phase = plan[0]
            if due is not None:
                await asyncio.sleep(max(0, (due - time.perf_counter_ns()) / 1e9))
            began = time.perf_counter_ns()
            async with asyncio.timeout(30):
                if case in ("mixed_swarm", "long_soak") and j % 8 == 1:
                    await s.step(replace(LOOKUP, name="held"))
                    await s.step(replace(COMMAND, name="held2"))
                    await s.step(Observe("check", "held", "poll"))
                    await s.step(COMMAND, delay=delay)
                    await s.step(Observe("resume", "held2"))
                    await s.step(Observe("resume", "held"))
                    op = "interleave"
                else:
                    op = phase.name
                    await s.step(phase, delay=delay if phase.callbacks else 0)
            samples.append(
                dict(
                    lane=i,
                    op=op,
                    wall_ns=time.perf_counter_ns() - (due or began),
                    offset_ns=began - start,
                    scheduled_ns=None if due is None else due - start,
                )
            )

    await together(lane(i) for i in range(n))


async def measure_load(binary, case, size, smoke, soak_seconds):
    hosts = size if case == "multi_host" else 1
    n = {"multi_host": 16, "parallel_cliff": 1, "noisy_neighbor": 8, "gc_cliff": 1}.get(
        case, size
    )
    async with AsyncExitStack() as stack:
        servers = [
            await stack.enter_async_context(running_host(binary)) for _ in range(hosts)
        ]
        samples = []
        snapshots = {}
        opened = time.perf_counter_ns()

        def snapshot(key):
            entries = [memory(proc) for _, proc in servers]
            snapshots[key] = {
                field: sum(e[field] for e in entries)
                for field in ("rss_bytes", "threads")
            }
            snapshots[key]["offset_ns"] = time.perf_counter_ns() - opened
            if case != "multi_host" and "peak_bytes" in entries[0]:
                snapshots[key]["peak_bytes"] = entries[0]["peak_bytes"]
            if (
                case == "multi_host"
                and sys.platform == "linux"
                and key in ("open", "end", "closed")
                and Path("/proc/self/smaps_rollup").exists()
            ):
                values = []
                for _, proc in servers:
                    try:
                        lines = (
                            Path(f"/proc/{proc.pid}/smaps_rollup")
                            .read_text()
                            .splitlines()
                        )
                    except PermissionError:
                        return
                    values.append(
                        next(
                            int(line.split()[1])
                            for line in lines
                            if line.startswith("Pss:")
                        )
                    )
                snapshots[key]["pss_bytes"] = sum(values) * 1024

        def cpu():
            return sum(
                t.user + t.system for t in (proc.cpu_times() for _, proc in servers)
            )

        async def activate(i):
            stub = servers[i % hosts][0]
            s = await open_session(stub, NAMES, {"held", "held2"})
            await s.step(
                Phase(
                    "seed",
                    1,
                    f'if(load("owner")!==undefined)throw Error("stale");store("owner",{i});text({i})',
                    str(i),
                )
            )
            return s

        async def check(s, i):
            if s.pending:
                raise ValueError("Unfinished workload")
            await s.step(
                Phase(
                    "owner",
                    1,
                    'text(load("owner"));text(typeof globalThis.dirty);globalThis.dirty=true',
                    (str(i), "undefined"),
                )
            )

        async def churn(i):
            for j in range(2 if smoke else 100):
                token = j * n + i
                t = time.perf_counter_ns()
                async with asyncio.timeout(30):
                    s = await activate(token)
                    await check(s, token)
                    await close(s)
                samples.append(
                    dict(lane=i, op="session", wall_ns=time.perf_counter_ns() - t)
                )

        async def monitor():
            index = 0
            while True:
                await asyncio.sleep(30 if case == "long_soak" else 0.05)
                index += 1
                snapshot(f"sample_{index}")

        async with asyncio.timeout(60):
            sessions = (
                [] if case == "agent_churn" else [await activate(i) for i in range(n)]
            )
            if len({(i % hosts, s.sid) for i, s in enumerate(sessions)}) != len(
                sessions
            ):
                raise ValueError("Duplicate session")
        plan = fixtures(case, size, sessions)
        snapshot("open")
        before = cpu()
        start = time.perf_counter_ns()
        async with asyncio.TaskGroup() as group:
            monitor_task = group.create_task(monitor())
            if case in WAVES:
                await waves(
                    case,
                    sessions,
                    plan,
                    1 if smoke or case == "parked_swarm" else 8,
                    samples,
                    snapshot,
                )
            elif case == "agent_churn":
                await together(churn(i) for i in range(n))
            elif case == "pool_cliff":
                for j in range(n * (2 if smoke else 16)):
                    i = j % n
                    async with asyncio.timeout(30):
                        began = time.perf_counter_ns()
                        await sessions[i].step(COMMAND)
                    samples.append(
                        dict(
                            lane=i, op="command", wall_ns=time.perf_counter_ns() - began
                        )
                    )
            else:
                await lanes(
                    case, size, sessions, samples, smoke, plan, start, soak_seconds
                )
            monitor_task.cancel()
        elapsed = time.perf_counter_ns() - start
        used = cpu() - before
        snapshot("end")
        async with asyncio.timeout(60):
            for i, s in enumerate(sessions):
                await check(s, i)
            await together(close(s) for s in sessions)
        await asyncio.sleep(0.65 if not smoke else 0.01)
        snapshot("closed")
        return dict(
            samples=samples, memory=snapshots, elapsed_ns=elapsed, cpu_s=used, checks={}
        )
