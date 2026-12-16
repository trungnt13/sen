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

If a call would cause a deadlock (including a job waiting only on
itself), raise module-level `DependencyCycleError` (a `RuntimeError` subclass)
in that caller instead of waiting. It may catch the error and keep working. Detect
deadlocks even when several jobs started independently. Cancelled or completed
calls no longer contribute waits; if two calls share a dependency, removing
one must not remove the other. Do not cancel or fail other jobs just to break a
cycle.

Add `await pool.wait_any(keys)` for a nonempty list of distinct active keys.
Wait for any one of those job instances to finish, successfully or not, and
return None. Never cancel the others. Raise KeyError for a missing key before
waiting. Apply the same caller, cancellation and deadlock rules as for run.

A job needs **all** its outstanding calls to finish, but each wait_any needs
only **one** alternative. Reject exactly the call that would make progress
impossible through these dependencies. Ignore waits outside the pool. For
example, if A waits for B or C, B may join A while C is free. If C then
tries to join A too, reject C's call. A path back to the caller alone no
longer proves deadlock.

Each DependencyCycleError must expose `exc.witness`, a frozenset of keys
explaining the deadlock **with the rejected call included**. Include the
originating job. For every job in the set there must be at least one of its
current calls whose targets are **all** in the set (run has one target).
Minimize the number of distinct keys, not just by removing redundant keys:
shared dependencies can make a larger local choice cheaper overall. Any
minimum is valid. Support up to 32 simultaneous jobs, with up to 14 jobs
having two outstanding calls and the rest at most one. Do not enumerate
all subsets of jobs.
