import asyncio
import tracemalloc
from unittest import TestCase

from solution import Config

check = TestCase()
events = []
defaults = {"b": 4, "a": 2}
c = Config(defaults, lambda *a: events.append((*a, c.get("b"))))
c.set("a", 2)
with c.transaction():
    c.set("b", 7)
    with check.assertRaises(ValueError), c.transaction():
        c.set("b", 5)
        c.set("x", True)
    assert c.get("b") == 7 and not events
    with c.transaction():
        c.set("a", 8)
        c.set("b", 9)
        c.set("c", 1)
    assert c.get("c") == 1 and not events
assert events == [("a", 2, 8, 9), ("b", 4, 9, 9), ("c", None, 1, 9)]
events.clear()
interrupt = KeyboardInterrupt()
with check.assertRaises(KeyboardInterrupt) as caught, c.transaction():
    with c.transaction():
        c.set("x", 4)
    raise interrupt
assert caught.exception is interrupt
defaults["x"] = 88
assert not events and c.get("x") == 88
with c.transaction():
    c.set("b", 2)
    c.set("b", 9)
assert not events
c.set("c", 11)
assert events == [("c", 1, 11, 9)]


async def isolation():
    from solution import ConflictError

    defaults = {"x": 2, "y": 3}
    log = []
    cfg = Config(defaults, lambda *args: log.append((*args, cfg.get("x"))))

    async def write(key, *values):
        for value in values:
            cfg.set(key, value)

    with cfg.transaction():
        cfg.set("x", 5)
        with check.assertRaises(LookupError), cfg.transaction():
            assert cfg.page("p", "s", 1) == []
            assert cfg.get("q") is None
            cfg.unset("x")
            assert cfg.get("x") == 2
            raise LookupError
        await asyncio.create_task(write("q", 9))
        with cfg.transaction():
            cfg.set("a", 7)
        assert cfg.get("x") == 5
    assert cfg.get("q") == 9
    assert log == [("q", None, 9, 2), ("a", None, 7, 5), ("x", 2, 5, 5)]

    async def no_change():
        with cfg.transaction():
            cfg.set("x", 1)
            cfg.set("x", 5)

    with cfg.transaction():
        cfg.unset("x")
        await asyncio.create_task(no_change())
    assert log[-1] == ("x", 5, 2, 2)

    for key, values in [("x", [2]), ("missing", [4]), ("q", [0, 9]), ("a", [8])]:
        with check.assertRaises(ConflictError) as caught, cfg.transaction():
            if key == "a":
                cfg.set("a", 1)
            else:
                with cfg.transaction():
                    before = cfg.get(key)
            if key != "q":
                cfg.set("lost", 10)
            await asyncio.create_task(write(key, *values))
            if key == "missing":
                assert cfg.get(key) is before is None
        assert isinstance(caught.exception, RuntimeError)
        assert cfg.get("lost") is None and cfg.get(key) == values[-1]
    assert log[4:] == [
        ("missing", None, 4, 2),
        ("q", 9, 0, 2),
        ("q", 0, 9, 2),
        ("a", 7, 8, 2),
    ]
    defaults["x"] = 17
    assert cfg.get("x") == 2
    cfg.unset("x")
    assert cfg.get("x") == 17

    assert log[-1] == ("x", 2, 17, 17)
    with cfg.transaction():
        cfg.set("p", 8)
        cfg.unset("q")
        assert cfg.page("n", "z", 1) == [("p", 8)]
        await asyncio.create_task(write("r", 1))
        assert cfg.page("p", "q", 2) == [("p", 8)]
    with check.assertRaises(ConflictError), cfg.transaction():
        with cfg.transaction():
            assert cfg.page("p", "z", 2) == [("p", 8), ("r", 1)]
        await asyncio.create_task(write("q", 5))
        assert cfg.page("p", "z", 2) == [("p", 8), ("r", 1)]
    with check.assertRaises(ConflictError), cfg.transaction():
        assert cfg.page("s", "z", 3) == []
        await asyncio.create_task(write("t", 2))

    async def pending():
        try:
            with cfg.transaction():
                cfg.set("x", 12)
                await asyncio.Future()
        except asyncio.CancelledError:
            with cfg.transaction():
                assert cfg.get("x") == 17
                cfg.set("y", 11)
            raise

    task = asyncio.create_task(pending())
    await asyncio.sleep(0)
    task.cancel()
    (error,) = await asyncio.gather(task, return_exceptions=True)
    assert isinstance(error, asyncio.CancelledError)
    assert log[-1] == ("y", 3, 11, 17)


asyncio.run(isolation())


async def snapshots():
    from solution import ConflictError

    cfg = Config({}, lambda *_: None)
    with cfg.transaction():
        for i in range(24_000):
            cfg.set(f"{i:05}", i)
    gates = [asyncio.Event() for _ in range(64)]
    entered = asyncio.Event()

    async def reader(index):
        finished = False
        with check.assertRaises(ConflictError), cfg.transaction():
            entered.set()
            await gates[index].wait()
            assert cfg.get("hot") == index
            assert cfg.get(f"{index:05}") == index
            assert cfg.get("23000") == 23000
            for n in range(128):
                lo = (index * 131 + n * 79) % 23990
                page = cfg.page(f"{lo:05}", "z", 3)
                assert page == [(f"{j:05}", j) for j in range(lo, lo + 3)]
            finished = True
        assert finished

    tasks = []
    tracemalloc.start()
    try:
        for i in range(64):
            cfg.set("hot", i)
            entered.clear()
            tasks.append(asyncio.create_task(reader(i)))
            await entered.wait()
        with cfg.transaction():
            for i in range(12_000):
                cfg.set(f"{i:05}", i + 1)
        for i in range(120_000):
            cfg.set("hot", 100 + i)
        for i in [*range(1, 64, 2), *range(62, -1, -2)]:
            gates[i].set()
            await tasks[i]
        assert cfg.get("hot") == 120_099 and cfg.get("00000") == 1
        peak = tracemalloc.get_traced_memory()[1]
        print("snapshot peak bytes", peak)
        assert peak <= 8 * 1024 * 1024
    finally:
        tracemalloc.stop()


asyncio.run(snapshots())
