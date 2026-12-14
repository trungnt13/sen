"""Drive fixed scripts, synchronized waves and independent session lanes."""

import asyncio
from collections import defaultdict
from random import Random
from time import monotonic

from host import Session, clock, pb, require, together
from workloads import CASES, COMMAND, LOOKUP, Callback, Observe, Phase
from workloads import command, tool

SWEEPS = dict(
    agent_swarm=(8, 16, 32),
    pool_cliff=(1, 2, 3, 4, 5, 8, 16, 32, 64),
    parallel_cliff=(1, 2, 4, 5, 8, 16),
    noisy_neighbor=("quiet", "busy"),
    parked_swarm=(16,),
    resume_storm=(16,),
    agent_churn=(10,),
    mixed_swarm=(16,),
    gc_cliff="256k 511k 512k 513k 1024k 1m 2m 4m 16m 24m 32m".split(),
    gc_collision=(8,),
    cancel_storm=(16,),
    session_isolation=(16,),
    long_soak=(8,),
    multi_host=(1, 2, 4, 8),
)
LANES = dict(multi_host=16, parallel_cliff=1, noisy_neighbor=8, gc_cliff=1)
WAVES = {"parked_swarm", "resume_storm", "cancel_storm", "parallel_cliff"}
NAMES = ["exec_command", "write_stdin", "tool_search", "t0"]
CPU = next(p for p in CASES["arithmetic"] if p.name == "module_add_20m")
MIX = "command command search poll search_parallel command_tail rows parallel loop".split()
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
    phases = CASES[case][:-1] if smoke and case == "lifecycle" else CASES[case]
    tools = [c.name for p in phases if isinstance(p, Phase) for c in p.callbacks]
    names = None if case in NO_TOOLS else list(dict.fromkeys(tools))
    targets = {p.target for p in phases if isinstance(p, Observe)}
    s = await Session().open(stub, names)
    active, samples, cycles = [s], defaultdict(list), []
    rec.start()
    for group in [phases] if targets else ([p] for p in phases):
        first = group[0]
        if first.name.startswith("after_"):
            delay = 32 if first.name == "after_32s" else 0.65
            await rec.idle(delay, monotonic())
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


def wave_job(i, j, parallel):
    p = tool(f"job_{j}", command(f"agent{i:02}_{j:02}"))
    if not parallel:
        return p
    loop = CASES["loop"][0]
    js = p.source + ";" + loop.source
    return p._replace(source=js, expected=(p.expected, loop.expected))


async def waves(rec, sessions, plans, samples, rounds):
    case = rec.case

    async def park(i, s):
        jobs = []
        for j, p in enumerate(plans[i]):
            admission = await s.step(p, park=True)
            jobs.append((i, j, s, p.name, admission["wall_ns"]))
        return jobs

    async def release(i, j, s, name, park_ns):
        cancel = case == "cancel_storm" and (j + turn // 2) % 2 == 0
        op = "terminate" if cancel else "wait"
        result = await s.step(Observe(op, name, op), wave=True)
        result.update(lane=i, slot=j, op=op, park_ns=park_ns, wall_ns=clock() - start)
        samples.append(result)

    for turn in range(rounds):
        async with asyncio.timeout(60):
            groups = await together(park(i, s) for i, s in enumerate(sessions))
            if not turn:
                rec.snapshot("parked")
            if case == "parked_swarm":
                await asyncio.sleep(0.65)
                rec.snapshot("held")
            jobs = [job for group in groups for job in group]
            order = jobs if turn % 2 else reversed(jobs)
            start = clock()
            await together(release(*job) for job in order)
            await together(s.drain() for s in sessions)
            require(not any(s.pending for s in sessions), "Pending cells after wave")


async def swarm(rec, stubs, size, smoke, seconds):
    case = rec.case
    n = LANES.get(case, size)
    mix = case in ("mixed_swarm", "long_soak")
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
            if case == "noisy_neighbor":
                phase = COMMAND if i else CPU
                due = j * (5 if i else 25) * 1_000_000
            elif mix:
                phase = CASES[rng.choice(MIX)][0]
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
                    await s.step(LOOKUP._replace(name="held"), park=True)
                    await s.step(COMMAND._replace(name="held2"), park=True)
                    await s.step(Observe("check", "held", "poll"))
                    await s.step(COMMAND, delay=delay)
                    await s.step(Observe("resume", "held2"))
                    await s.step(Observe("resume", "held"))
                    op = "interleave"
                else:
                    await s.step(phase, delay=delay if phase.callbacks else 0)
                    op = phase.name
            wall = clock() - start - (began if due is None else due)
            t = dict(lane=i, op=op, offset_ns=began, scheduled_ns=due, wall_ns=wall)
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
        parallel = case == "parallel_cliff"
        slots = range(size if parallel else 4)
        plan = [[wave_job(i, j, parallel) for j in slots] for i in range(n)]
    start = rec.start()
    async with asyncio.TaskGroup() as group:
        monitor = group.create_task(rec.monitor())
        if case in WAVES:
            rounds = 1 if smoke or case == "parked_swarm" else 8
            await waves(rec, sessions, plan, samples, rounds)
        elif case == "pool_cliff":
            for _ in range(2 if smoke else 16):
                for i, s in enumerate(sessions):
                    async with asyncio.timeout(30):
                        began = clock()
                        await s.step(COMMAND)
                    samples.append(dict(lane=i, op="command", wall_ns=clock() - began))
        else:
            await together(lane(i) for i in range(1 if size == "quiet" else 0, n))
        monitor.cancel()
    result = rec.finish(samples, {})
    rec.snapshot("end")
    async with asyncio.timeout(60):
        for i, s in enumerate(sessions):
            await check(s, i)
        await together(s.close() for s in sessions)
    await asyncio.sleep(0.01 if smoke else 0.65)
    rec.snapshot("closed")
    return result
