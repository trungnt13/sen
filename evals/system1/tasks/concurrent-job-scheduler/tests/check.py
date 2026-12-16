import asyncio
from unittest import TestCase

from solution import Pool


async def unused():
    raise AssertionError("existing job should be joined")


async def cancel(task):
    task.cancel()
    (error,) = await asyncio.gather(task, return_exceptions=True)
    assert isinstance(error, asyncio.CancelledError)


async def check():
    pool = Pool()
    count = 0
    start, release = asyncio.Event(), asyncio.Event()

    async def job():
        nonlocal count
        count += 1
        start.set()
        await release.wait()
        return count

    group = [asyncio.create_task(pool.run("A", job)) for _ in range(7)]
    await start.wait()
    await cancel(group[0])
    group.append(asyncio.create_task(pool.run("A", job)))

    async def inner():
        return 73

    assert await pool.run("B", lambda: pool.run("C", inner)) == 73
    release.set()
    assert await asyncio.gather(*group[1:]) == [1] * 7 and count == 1
    assert await pool.run("A", job) == 2

    async def broken():
        raise ValueError("failure")

    errors = await asyncio.gather(
        *(pool.run("A", broken) for _ in range(3)), return_exceptions=True
    )
    assert all(isinstance(e, ValueError) and e is errors[0] for e in errors)
    assert await pool.run("A", inner) == 73
    finished = asyncio.Event()
    start.clear()
    release.clear()

    async def abandoned():
        start.set()
        await release.wait()
        finished.set()

    waiter = asyncio.create_task(pool.run("B", abandoned))
    await start.wait()
    await cancel(waiter)
    release.set()
    await finished.wait()
    await asyncio.sleep(0)
    assert not pool.jobs


async def cycle(call, keys):
    from solution import DependencyCycleError

    with TestCase().assertRaises(DependencyCycleError) as caught:
        await call
    exc = caught.exception
    assert isinstance(exc, RuntimeError) and type(exc.witness) is frozenset
    assert exc.witness == frozenset(keys)


async def dependencies():
    asyncio.get_running_loop().set_task_factory(asyncio.eager_task_factory)
    pool = Pool()
    children = []
    children_started = asyncio.Event()
    first, first_done, second, joining, finish_a = (asyncio.Event() for _ in range(5))

    async def b():
        await first.wait()
        await cycle(pool.run("A", unused), "AB")
        first_done.set()
        await second.wait()
        joining.set()
        return await pool.run("A", unused)

    async def join_b(last):
        if last:
            children_started.set()
        return await pool.run("B", unused)

    async def alternative():
        await joining.wait()
        await cycle(pool.run("A", unused), "ABC")
        await cycle(pool.wait_any(["A", "B"]), "ABC")
        finish_a.set()
        raise ValueError("alternative failed")

    async def a():
        await cycle(pool.run("A", unused), "A")
        children.extend(asyncio.create_task(join_b(last)) for last in (False, True))
        await choose.wait()
        assert await pool.wait_any(["B", "C"]) is None
        assert finish_a.is_set() and "B" in pool.jobs
        return 17

    # Start independent roots. Two child calls from A subsequently wait on B.
    choose = asyncio.Event()
    job_b = asyncio.create_task(pool.run("B", b))
    job_a = asyncio.create_task(pool.run("A", a))
    await children_started.wait()
    await cancel(children[0])
    first.set()
    await first_done.wait()
    await cancel(children[1])
    job_c = asyncio.create_task(pool.run("C", alternative))
    with TestCase().assertRaises(KeyError):
        await pool.wait_any(["B", "missing"])
    choose.set()
    await asyncio.sleep(0)
    second.set()
    (error,) = await asyncio.gather(job_c, return_exceptions=True)
    assert isinstance(error, ValueError)
    assert await asyncio.gather(job_a, job_b) == [17, 17]

    async def nested():
        await cycle(pool.run("A", unused), "ABC")
        return 7

    # Eager-started descendants must already see both waits in A -> B -> C.
    result = await pool.run("A", lambda: pool.run("B", lambda: pool.run("C", nested)))
    assert result == 7
    assert not pool.jobs


async def key_reuse():
    pool = Pool()
    proceed, a_start, b_join, child_join, finish = (asyncio.Event() for _ in range(5))

    async def descendant():
        await proceed.wait()
        child_join.set()
        return await pool.run("B", unused)

    async def old():
        return asyncio.create_task(descendant())

    async def fresh():
        a_start.set()
        await finish.wait()
        return 42

    async def b():
        b_join.set()
        return await pool.run("A", unused)

    child = await pool.run("A", old)
    job_a = asyncio.create_task(pool.run("A", fresh))
    await a_start.wait()
    job_b = asyncio.create_task(pool.run("B", b))
    await b_join.wait()
    proceed.set()
    await child_join.wait()
    finish.set()
    assert await asyncio.gather(job_a, job_b, child) == [42, 42, 42]
    assert not pool.jobs


async def witness():
    pool = Pool()
    started = asyncio.Queue()

    async def wait(keys):
        started.put_nowait(None)
        await pool.wait_any(keys)

    async def worker(i):
        if i == 0:
            for _ in range(2 * 13 + 15):
                await started.get()
            await cycle(pool.wait_any(list(range(1, 14))), range(16))
        elif i < 14:
            # One private target per worker or the same two shared targets.
            await asyncio.gather(wait([15 + i]), wait([14, 15]))
        else:
            await wait([0])

    await asyncio.gather(*(pool.run(i, lambda i=i: worker(i)) for i in range(29)))


for scenario in [check, dependencies, key_reuse, witness]:
    asyncio.run(asyncio.wait_for(scenario(), 2))
