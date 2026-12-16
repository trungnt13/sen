"""Drive fixed scripts, synchronized waves and independent session lanes."""

import asyncio
from collections import defaultdict
from random import Random
from time import monotonic

from host import Session, clock, pb, require, together
from workloads import CASES, COMMAND, JS_TOOLS, LOOKUP, Callback, Observe, Phase
from workloads import command, command_shapes, pauses, tool, via_variable

SWEEPS = dict(
    agent_swarm=(8, 16, 32),
    pool_cliff=(1, 2, 3, 4, 5, 8, 16, 32, 64),
    parallel_cliff=(1, 2, 4, 5, 8, 16),
    noisy_neighbor=("quiet", "busy"),
    parked_swarm=(16,),
    resume_storm=(16,),
    agent_churn=(10,),
    mixed_swarm=(16,),
    gc_cliff="1k 256k 511k 512k 513k 1024k 2048k 1m 2m 4m 16m 24m 32m".split(),
    gc_collision=(8,),
    cancel_storm=(16,),
    session_isolation=(16,),
    long_soak=(8,),
    multi_host=(1, 2, 4, 8),
    gc_cadence=[
        f"{n}-{mode}" for n in (1, 4, 5, 8, 16, 32) for mode in ("serial", "parallel")
    ],
    cancel_cliff=[f"{n}-{rate}" for n in (64, 32, 16, 8, 4) for rate in (0, 50, 100)],
    cleanup_interference=("held", "resume", "cancel", "alternate"),
    post_cancel_recovery=[
        f"{target}-{ms}"
        for ms in (0, 1, 5, 25, 100, 350)
        for target in ("reused", "independent")
    ],
)
for control in ("agent_swarm", "resume_storm", "cancel_storm", "mixed_swarm"):
    SWEEPS[control + "_js"] = SWEEPS[control]
LANES = dict(multi_host=16, parallel_cliff=1, noisy_neighbor=8, gc_cliff=1)
PROBES = {"cleanup_interference", "post_cancel_recovery"}
WAVES = PROBES | {
    "parked_swarm",
    "resume_storm",
    "cancel_storm",
    "parallel_cliff",
    "cancel_cliff",
}
NAMES = ["exec_command", "write_stdin", "tool_search", "t0"]
CPU = next(p for p in CASES["arithmetic"] if p.name == "module_add_20m")
MIX = "command command search poll search_parallel command_tail rows parallel loop".split()
JS_MIX = [p.name for p in JS_TOOLS] + ["poll", "rows", "loop"]

OWNER = 'text(load("owner"));text(typeof globalThis.dirty);globalThis.dirty=true'
NO_TOOLS = {"mixed", "arithmetic", "timer", "sessions", "lifecycle"}


def allocation(size):
    n = int(size[:-1])
    if size.endswith("k"):
        length = n * 1024
        cb = Callback(b'"' + b"x" * length + b'"')
        js = 'const s=await tools.t0({});text(s.length+":"+s.at(-1))'
        return Phase("external", 1, js, f"{length}:x", (cb,))
    length = n * 1024 * 1024 // 8
    js = f"const a=new Array({length}).fill(0.5);text(a.length+a.at(-1))"
    return Phase("array", 1, js, f"{length}.5")


async def core(rec, stub, smoke):
    case = rec.case
    phases = [p for p in CASES[case] if not smoke or pauses.get(p.name, 0) < 1]
    tools = [
        c.name for p in phases if isinstance(p, Phase) for c in p.callbacks + p.followup
    ]
    names = None if case in NO_TOOLS else list(dict.fromkeys(tools))
    targets = {p.target for p in phases if isinstance(p, Observe)}
    s = await Session().open(stub, names)
    active, samples, cycles = [s], defaultdict(list), []
    rec.start()
    for group in [phases] if targets else ([p] for p in phases):
        first = group[0]
        if first.name in pauses:
            await rec.idle(pauses[first.name], monotonic())
        repeat = first.count
        if smoke and case != "sessions" and (targets or first.expected is not None):
            repeat = min(repeat, 3)
        if case == "sustained":
            active += [await Session().open(stub, names) for _ in range(3)]
            barrier = asyncio.Barrier(len(active))
        for i in range(1, repeat + 1):
            start = clock()
            if case == "sustained":
                jobs = (x.step(first, barrier=barrier) for x in active)
                async with asyncio.timeout(15):
                    batch = await together(jobs)
                cycles.append(clock() - start)
                for lane, item in enumerate(batch):
                    samples[f"lane_{lane}"].append(item)
                continue
            if case == "sessions" and i > 1:
                active.append(await Session().open(stub, names))
            for p in group:
                async with asyncio.timeout(15):
                    item = await active[-1].step(p, park=p.name in targets)
                samples[p.name].append(item)
                if p.name == "allocate" and i == repeat:
                    cell = s.pending[p.name][1]
                    rec.snapshot(p.name)
            require(not s.pending, "Unobserved cell")
            if targets:
                cycles.append(clock() - start)
            if case == "sessions" and i in (1, 8, 32, 33, repeat):
                await asyncio.sleep(0.65)
                ids = {x.sid for x in active if not x.events.done()}
                require(len(ids) == i, "Lost session")
                rec.snapshot(f"live_{i}")
        if case == "sessions":
            while len(active) > 1:
                await active.pop(1).close()
            await asyncio.sleep(0.65)
            require(not s.events.done(), "Lost first session")
            rec.snapshot("back_1")
        else:
            rec.snapshot(group[-1].name)
    result = rec.finish(samples, s.checks, cycle_wall_ns=cycles)
    if case == "terminate":
        req = pb.WaitRequest(session_id=s.sid, cell_id=cell, wait_id="retired")
        reply = await stub.Wait(req, timeout=15)
        require(reply.missing_cell.cell_id == cell, "Cell still live")
        await asyncio.sleep(0.5)
        rec.snapshot("retired")
    for session in [*active[1:], s]:
        await session.close()
    if case == "sessions":
        await asyncio.sleep(0.65)
    rec.snapshot("closed")
    if case == "mixed":
        closed = monotonic()
        for delay in [0.5] if smoke else [0.5, 32]:
            await rec.idle(delay, closed)
    return result


def wave_job(i, j, case):
    cb = command(f"agent{i:02}_{j:02}")
    if case in ("resume_storm_js", "cancel_storm_js"):
        shapes = command_shapes(cb)
        return shapes[(i + j) % len(shapes)]._replace(name=f"job_{j}")
    p = tool(f"job_{j}", cb)
    if case != "parallel_cliff":
        return p
    loop = CASES["loop"][0]
    js = p.source + ";" + loop.source
    return p._replace(source=js, expected=(p.expected, loop.expected))


async def run_rounds(sessions, samples, phase, count, parallel):
    async def one(i, session):
        async with asyncio.timeout(30):
            began = clock()
            item = await session.step(phase)
        if phase is COMMAND:
            item.update(rpc_ns=item["wall_ns"], wall_ns=clock() - began)
        else:
            item["ordinal"] = ordinal
        samples.append(dict(item, lane=i, op=phase.name))

    for ordinal in range(1, count + 1):
        jobs = (one(i, s) for i, s in enumerate(sessions))
        if parallel:
            await together(jobs)
        else:
            for job in jobs:
                await job


async def waves(rec, sessions, plans, samples, rounds, size):
    case = rec.case.removesuffix("_js")
    background = sessions[: len(plans)]
    width = len(plans[0])
    drain = sessions if case == "post_cancel_recovery" else background
    windows = []
    rate = 50 if case == "cancel_storm" else 0
    if case == "cancel_cliff":
        rate = int(size.split("-")[1])
    elif case == "post_cancel_recovery" or size == "cancel":
        rate = 100

    async def park(i, s):
        jobs = []
        for j, p in enumerate(plans[i]):
            admission = await s.step(p, park=True)
            jobs.append((i, j, s, p.name, admission))
        return jobs

    async def release(i, j, s, name, admission):
        half = (i * width + j + turn // 2) % 2 == 0
        cancel = (
            rate == 100 or (rate == 50 and half) or (size == "alternate" and turn % 2)
        )
        op = "terminate" if cancel else "wait"
        result = await s.step(Observe(op, name, op), wave=True)
        result.update(
            lane=i,
            slot=j,
            op=op,
            wave=turn,
            rpc_ns=result["wall_ns"],
            park_ns=admission["wall_ns"],
            park_host_ns=admission["host_ns"],
            wall_ns=clock() - start,
        )
        samples.append(result)

    async def probe(i, name, origin, due):
        remaining = origin + due - clock()
        if remaining > 0:
            await asyncio.sleep(remaining / 1e9)
        began = clock() - origin
        result = await sessions[i].step(COMMAND, wave=case == "post_cancel_recovery")
        result.update(
            lane=i,
            op=name,
            wave=turn,
            scheduled_ns=due,
            offset_ns=began,
            rpc_ns=result["wall_ns"],
            wall_ns=clock() - origin - due,
        )
        samples.append(result)

    async def foreground():
        # One outstanding command. Preserve backlog instead of resetting late arrivals.
        for j in range(24):
            name = ("early", "release", "late")[j // 8]
            await probe(len(background), name, origin, j * 2_000_000)

    for turn in range(rounds):
        async with asyncio.timeout(60):
            groups = await together(park(i, s) for i, s in enumerate(background))
            if not turn:
                rec.snapshot("parked")
            if case == "parked_swarm":
                await asyncio.sleep(0.65)
                rec.snapshot("held")
            jobs = [job for group in groups for job in group]
            # Balance ordering within each treatment, not just across the run.
            forward = turn // 2 if size == "alternate" else turn
            order = jobs if forward % 2 else reversed(jobs)
            async with asyncio.TaskGroup() as group:
                if case == "cleanup_interference":
                    origin = clock()
                    traffic = group.create_task(foreground())
                    if size == "held":
                        await traffic
                    else:
                        await asyncio.sleep(0.016)
                start = clock()
                await together(release(*job) for job in order)
                acknowledged = clock()
                if case == "post_cancel_recovery":
                    target, ms = size.split("-")
                    lane = 0 if target == "reused" else len(background)
                    await probe(lane, target, acknowledged, int(ms) * 1_000_000)
                if case == "cleanup_interference":
                    windows.append(
                        dict(start_ns=start - origin, end_ns=acknowledged - origin)
                    )
                await together(s.drain() for s in drain)
            require(not any(s.pending for s in sessions), "Pending cells after wave")
    return windows


async def swarm(rec, stubs, size, smoke, seconds):
    case = rec.case.removesuffix("_js")
    n = LANES.get(case, size)
    if case in ("gc_cadence", "cancel_cliff"):
        n = int(size.split("-")[0])
    elif case in PROBES:
        n = 17  # 16 background sessions plus a separate foreground session
    windows = []
    mix = case in ("mixed_swarm", "long_soak")
    choices = MIX
    first, second, current = LOOKUP, COMMAND, COMMAND
    if rec.case == "mixed_swarm_js":
        choices = JS_MIX
        first = LOOKUP._replace(source=via_variable(LOOKUP.callbacks[0]))
        second = CASES["command_transform"][0]
        current = CASES["command_dynamic"][0]
        current = current._replace(
            source=current.source + ';store("visits",(load("visits")??0)+1)'
        )
    samples = []
    barrier = asyncio.Barrier(n)
    counts = dict(long_soak=seconds * 4, gc_cliff=32, gc_collision=32, agent_churn=100)

    async def activate(i):
        stub = stubs[i % len(stubs)]
        session = await Session().open(stub, NAMES)
        js = f'if(load("owner")!==undefined)throw Error("stale");store("owner",{i});text({i})'
        await session.step(Phase("seed", 1, js, str(i)))
        return session

    async def check(s, i):
        require(not s.pending, "Unfinished workload")
        if rec.case == "mixed_swarm_js":
            await s.step(
                Phase("visits", 1, 'text(load("visits"))', "1" if smoke else "8")
            )
        await s.step(Phase("owner", 1, OWNER, (str(i), "undefined")))

    async def lane(i):
        rng = Random(1701 + i)
        repeat = counts.get(case, 64)
        if case == "noisy_neighbor":
            repeat = 120 if i else 24
        if smoke:
            repeat = 2 if case == "agent_churn" else 4
        for j in range(repeat):
            if case == "agent_churn":
                token = j * n + i
                began = clock()
                async with asyncio.timeout(30):
                    s = await activate(token)
                    await check(s, token)
                    await s.close()
                samples.append(dict(lane=i, op="session", wall_ns=clock() - began))
                continue
            s = sessions[i]
            phase, delay, due = plan[i], 0, None
            if rec.case == "agent_swarm_js":
                phase = JS_TOOLS[(i + j) % len(JS_TOOLS)]
            elif case == "noisy_neighbor":
                phase = COMMAND if i else CPU
                due = j * (5 if i else 25) * 1_000_000
            elif mix:
                phase = CASES[rng.choice(choices)][0]
                delay = rng.choice((0, 0.001, 0.005))
                if case == "long_soak":
                    due = (j * 250 + rng.randrange(200)) * 1_000_000
                elif j % 8 == 0:
                    await asyncio.sleep(rng.random() * 0.02)
            elif case == "gc_collision":
                phase = collision[j % 2]
                await barrier.wait()
            if due is not None:
                await asyncio.sleep(max(0, (start + due - clock()) / 1e9))
            began = clock() - start
            async with asyncio.timeout(30):
                if mix and j % 8 == 1:
                    parts = [
                        await s.step(first._replace(name="held"), park=True),
                        await s.step(second._replace(name="held2"), park=True),
                        await s.step(Observe("check", "held", "poll")),
                        await s.step(current, delay=delay),
                        await s.step(Observe("resume", "held2")),
                        await s.step(Observe("resume", "held")),
                    ]
                    op = "interleave"
                else:
                    parts = [await s.step(phase, delay=delay if phase.callbacks else 0)]
                    op = phase.name
            wall = clock() - start - (began if due is None else due)
            t = dict(lane=i, op=op, offset_ns=began, scheduled_ns=due, wall_ns=wall)
            t.update(
                rpc_ns=sum(x["wall_ns"] for x in parts),
                host_ns=sum(x["host_ns"] for x in parts),
            )
            samples.append(t)

    async with asyncio.timeout(60):
        total = 0 if case == "agent_churn" else n
        sessions = [await activate(i) for i in range(total)]
    ids = {(i % len(stubs), s.sid) for i, s in enumerate(sessions)}
    require(len(ids) == total, "Duplicate session")
    plan = [COMMAND] * n
    if case == "session_isolation":
        for i in range(n):
            p = tool("owner", command(f"lane{i:02}"))
            guard = f'if(load("owner")!=={i}||"dirty" in globalThis)throw Error("isolation");globalThis.dirty=true;'
            plan[i] = p._replace(source=guard + p.source)
    elif case == "gc_cliff":
        plan[0] = allocation(size)
    elif case == "gc_collision":
        collision = allocation("513k"), allocation("2m")
    elif case in WAVES:
        width = size if case == "parallel_cliff" else 4
        if case == "cancel_cliff":
            width = 64 // n
        lanes = 16 if case in PROBES else n
        plan = [[wave_job(i, j, rec.case) for j in range(width)] for i in range(lanes)]
    start = rec.start()
    async with asyncio.TaskGroup() as group:
        monitor = group.create_task(rec.monitor())
        if case in WAVES:
            rounds = 1 if smoke or case == "parked_swarm" else 8
            if smoke and size == "alternate":
                rounds = 2
            windows = await waves(rec, sessions, plan, samples, rounds, size)
        elif case == "gc_cadence":
            add = Phase("add", 1, "text(20+22)", "42")
            await run_rounds(
                sessions, samples, add, 4 if smoke else 128, size.endswith("-parallel")
            )
        elif case == "pool_cliff":
            await run_rounds(
                sessions, samples, COMMAND, 2 if smoke else 16, parallel=False
            )
        else:
            await together(lane(i) for i in range(1 if size == "quiet" else 0, n))
        monitor.cancel()
    result = rec.finish(samples, {})
    if windows:
        result["release_windows"] = windows
    async with asyncio.timeout(60):
        for i, s in enumerate(sessions):
            await check(s, i)
        await together(s.close() for s in sessions)
    await asyncio.sleep(0.01 if smoke else 0.65)
    rec.snapshot("closed")
    return result
