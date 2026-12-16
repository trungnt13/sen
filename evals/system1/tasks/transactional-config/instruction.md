Use Python 3.14 standard library only. Change only /app/solution.py.

Extend Config with a synchronous `with c.transaction():` context manager
and `c.unset(key)` to remove a local override and resume inheritance. Preserve
set validation (reject immediately) and nontransactional behavior. Defaults
may change between transactions but not while any is open. Keys are strings.

- Use one event loop, no threads. Support synchronous callers too. A transaction
  can span awaits. Each asyncio task, even one launched inside a transaction,
  is an independent caller. Reads see the outer entry snapshot plus that
  caller's staged changes. Outside a transaction reads see the latest commit.
- Nesting in the same task creates savepoints. Merge successful scopes into
  their parent. On any escaping exception roll back that scope's writes
  **and read dependencies**, then re-raise.
- At outer commit, raise module-level `ConflictError` (a RuntimeError) and
  publish nothing if another caller committed a change since entry to any
  key read or written by this transaction. Include blind writes, missing
  reads and read-only transactions. Count changes to local presence or value,
  even an override equal to its default, and changes since reversed by a
  separate commit. A commit with no net local change does not count.
- Otherwise merge only staged writes; keep unrelated concurrent commits.
  Publish one notification per effective value change in sorted key order
  after the entire commit becomes visible. Callbacks only read. Failed or
  cancelled transactions must leave the caller ready for its next transaction.

Implement `c.page(lo, hi, limit)` for a configuration browser. Return a
list of up to `limit` (key, value) tuples for the first local overrides
in Python string order with `lo <= key < hi`. The limit is positive. Use the
same snapshot and staged writes as get. Include overrides equal to a default
but not inherited keys. Reading a page registers the whole interval as a
read dependency, including gaps where another caller might insert a key.
If the page is full, stop the dependency at the final returned key inclusive:
changes after it do not conflict with that page. Apply the same rollback,
conflict and change rules as for point reads.

This is a live configuration service. Do not copy the full store per snapshot
or retain unbounded write history. After loading 24,000 local keys, the grader
allows 8 MiB of additional peak Python allocations (tracemalloc). It opens
64 overlapping snapshots at distinct revisions, updates 12,000 keys and
repeatedly overwrites one hot key 120,000 times. Readers issue 8,192
short page queries in total, may first access a key after these changes
and finish out of order. The full grader has 10 s on one CPU. Do not alter
tracing.
