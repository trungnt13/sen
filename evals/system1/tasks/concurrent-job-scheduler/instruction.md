Use Python 3.14 standard library only. Change only /app/solution.py.

Fix `await Pool.run(key, factory)` in this single-event-loop asyncio job pool.
A factory is a zero-argument async callable. Overlapping callers for the same
unfinished key join one factory and receive its result or the same exception.
Cancelling any waiter must not cancel the factory, even if nobody is left
waiting. A call after completion starts a fresh job, including after failure.
Jobs on different keys must overlap. Release finished entries from `jobs`.
Support asyncio's default and eager task factories. Do not poll.

Factories can await other keys on the same pool, directly or through child
tasks (for example via `asyncio.gather`). While the originating factory is
unfinished, each such call waits on behalf of that job. Calls outside a job,
or from descendants whose originating job is already finished, are ordinary
waiters. Dependencies are between job instances, not historical key names.

If a call would close a cycle of current waits (including a job waiting on
itself), raise module-level `DependencyCycleError` (a `RuntimeError` subclass)
in that caller instead of waiting. It may catch the error and keep working. Detect
cycles even when several jobs started independently. Cancelled or completed
calls no longer contribute waits; if two calls share a dependency, removing
one must not remove the other. Do not cancel or fail other jobs just to break a
cycle.
