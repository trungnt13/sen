import asyncio
from contextlib import contextmanager
from contextvars import ContextVar


class DependencyCycleError(RuntimeError):
    def __init__(self, jobs):
        self.witness = frozenset(job.key for job in jobs)
        super().__init__(self.witness)


def minimum_witness(source, blocked):
    # Grow a proof from the caller. A job needs just one fully trapped call.
    best = blocked

    def search(chosen):
        nonlocal best
        if len(chosen) >= len(best):
            return
        for job in chosen:
            if not any(chosen.issuperset(group) for group in job.waits):
                for group in job.waits:
                    if blocked.issuperset(group):
                        search(chosen.union(group))
                return
        best = chosen

    search({source})
    return best


class Job:
    def __init__(self, key):
        self.key = key
        self.result = asyncio.get_running_loop().create_future()
        self.waits = []
        self.task = None


class Pool:
    def __init__(self):
        self.jobs = {}
        self.origin = ContextVar("origin", default=None)

    async def run(self, key, factory):
        target = self.jobs.get(key)
        new = target is None
        if new:
            target = self.jobs[key] = Job(key)
        with self._waiting((target,)):
            if new:
                # Reserve the job and add its incoming wait before eager execution.
                target.task = asyncio.create_task(self._execute(key, factory, target))
            return await asyncio.shield(target.result)

    async def wait_any(self, keys):
        targets = tuple(self.jobs[k] for k in keys)
        with self._waiting(targets):
            await asyncio.wait(
                [job.result for job in targets], return_when=asyncio.FIRST_COMPLETED
            )

    @contextmanager
    def _waiting(self, targets):
        source = self.origin.get()
        if source is None or source.result.done():
            yield
            return
        source.waits.append(targets)
        try:
            # Remove jobs that can finish without help from the remaining jobs.
            blocked = set(self.jobs.values())
            while source in blocked:
                ready = {
                    job
                    for job in blocked
                    if all(any(t not in blocked for t in group) for group in job.waits)
                }
                if not ready:
                    raise DependencyCycleError(minimum_witness(source, blocked))
                blocked -= ready
            yield
        finally:
            source.waits.remove(targets)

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
