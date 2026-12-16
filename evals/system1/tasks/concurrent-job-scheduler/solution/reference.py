import asyncio
from collections import Counter
from contextvars import ContextVar


class DependencyCycleError(RuntimeError):
    pass


class Job:
    def __init__(self):
        self.result = asyncio.get_running_loop().create_future()
        self.waits = Counter()
        self.task = None


class Pool:
    def __init__(self):
        self.jobs = {}
        self.origin = ContextVar("origin", default=None)

    async def run(self, key, factory):
        source = self.origin.get()
        if source is not None and source.result.done():
            source = None
        target = self.jobs.get(key)
        new = target is None
        if new:
            target = self.jobs[key] = Job()
        if source is not None:
            pending = [target]
            seen = set()
            while pending:
                job = pending.pop()
                if job.result.done() or job in seen:
                    continue
                if job is source:
                    raise DependencyCycleError(key)
                seen.add(job)
                pending.extend(job.waits)
            source.waits[target] += 1
        try:
            if new:
                # Reserve the job and add its incoming wait before eager execution.
                target.task = asyncio.create_task(self._execute(key, factory, target))
            return await asyncio.shield(target.result)
        finally:
            if source is not None:
                source.waits[target] -= 1
                if not source.waits[target]:
                    del source.waits[target]

    async def _execute(self, key, factory, job):
        token = self.origin.set(job)
        try:
            job.result.set_result(await factory())
        except BaseException as exc:  # noqa: BLE001 - forward cancellation and failures to all waiters
            job.result.set_exception(exc)
            # The last waiter may already have cancelled.
            job.result.exception()
        finally:
            self.origin.reset(token)
            del self.jobs[key]
