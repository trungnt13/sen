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


asyncio.run(asyncio.wait_for(check(), 2))
