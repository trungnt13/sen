import asyncio

from solution import Pool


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
    group[0].cancel()
    (cancelled,) = await asyncio.gather(group[0], return_exceptions=True)
    assert isinstance(cancelled, asyncio.CancelledError)
    group.append(asyncio.create_task(pool.run("A", job)))

    async def inner():
        return 73

    async def outer():
        return await pool.run("C", inner)

    assert await pool.run("B", outer) == 73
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
    waiter.cancel()
    (cancelled,) = await asyncio.gather(waiter, return_exceptions=True)
    assert isinstance(cancelled, asyncio.CancelledError)
    release.set()
    await finished.wait()
    await asyncio.sleep(0)
    assert not pool.jobs


async def cycle(call):
    from solution import DependencyCycleError

    try:
        await call
    except DependencyCycleError as exc:
        assert isinstance(exc, RuntimeError)
    else:
        raise AssertionError("cycle was not rejected")


async def dependencies():
    loop = asyncio.get_running_loop()
    loop.set_task_factory(asyncio.eager_task_factory)
    pool = Pool()
    children = []
    b_started, children_started = asyncio.Event(), asyncio.Event()
    first, first_done, second, joining, finish_a = (asyncio.Event() for _ in range(5))

    async def unused():
        raise AssertionError("existing job should be joined")

    async def b():
        b_started.set()
        await first.wait()
        await cycle(pool.run("A", unused))
        first_done.set()
        await second.wait()
        joining.set()
        return await pool.run("A", unused)

    async def join_b(last):
        if last:
            children_started.set()
        return await pool.run("B", unused)

    async def a():
        await cycle(pool.run("A", unused))
        children.extend(asyncio.create_task(join_b(last)) for last in (False, True))
        await finish_a.wait()
        return 17

    # Start independent roots. Two child calls from A subsequently wait on B.
    job_b = asyncio.create_task(pool.run("B", b))
    await b_started.wait()
    job_a = asyncio.create_task(pool.run("A", a))
    await children_started.wait()
    children[0].cancel()
    (cancelled,) = await asyncio.gather(children[0], return_exceptions=True)
    assert isinstance(cancelled, asyncio.CancelledError)
    first.set()
    await first_done.wait()
    children[1].cancel()
    (cancelled,) = await asyncio.gather(children[1], return_exceptions=True)
    assert isinstance(cancelled, asyncio.CancelledError)
    second.set()
    await joining.wait()
    finish_a.set()
    assert await asyncio.gather(job_a, job_b) == [17, 17]

    async def nested():
        await cycle(pool.run("A", unused))
        return 7

    async def middle():
        return await pool.run("C", nested)

    async def fresh():
        return await pool.run("B", middle)

    # Eager-started descendants must already see both waits in A -> B -> C.
    assert await pool.run("A", fresh) == 7
    assert not pool.jobs


async def key_reuse():
    pool = Pool()
    proceed, a_started, b_joining, child_joining, finish = (
        asyncio.Event() for _ in range(5)
    )

    async def unused():
        raise AssertionError("existing job should be joined")

    async def descendant():
        await proceed.wait()
        child_joining.set()
        return await pool.run("B", unused)

    async def old():
        return asyncio.create_task(descendant())

    async def fresh():
        a_started.set()
        await finish.wait()
        return 42

    async def b():
        b_joining.set()
        return await pool.run("A", unused)

    child = await pool.run("A", old)
    job_a = asyncio.create_task(pool.run("A", fresh))
    await a_started.wait()
    job_b = asyncio.create_task(pool.run("B", b))
    await b_joining.wait()
    proceed.set()
    await child_joining.wait()
    finish.set()
    assert await asyncio.gather(job_a, job_b, child) == [42, 42, 42]
    assert not pool.jobs


asyncio.run(asyncio.wait_for(check(), 2))
asyncio.run(asyncio.wait_for(dependencies(), 2))
asyncio.run(asyncio.wait_for(key_reuse(), 2))
