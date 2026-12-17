Use Python 3.14 standard library only. Change only /app/solution.py.

Implement `balance(db, acct, as_of=None)` using SQLite queries on the supplied
connection. Only `archive` and `ledger` are authoritative. For each transaction,
the winning row is the highest revision **at or below** `as_of` across both
tables, or the latest row if `as_of` is None. Ledger wins equal revisions.
A row replaces the transaction's owner and delta, not just its amount.
A winning void row removes the transaction; it never exposes an older row.
Sum winning nonvoid deltas for the requested account, returning integer zero
if there are none. Each table has at most one row per (txn, revision);
all fields are non-null integers, and ordinary integer summation fits in 64 bits.

The read-only schema has indexes on (acct, txn, revision), (acct, revision, txn),
and (txn, revision) on both tables. Use them as supplied; don't write, change
connection settings, or cache data across calls. Calls must see the connection's
current data, including its own uncommitted inserts. Candidate selection, winner
selection, and summation must run in SQL. Bounded SQL probes are allowed.

Each graded lookup must use fewer than 16,000 SQLite VM instructions in total.
Some accounts have few distinct transactions but many revisions before the
cutoff. Others have thousands of distinct transactions but only a few rows
before the cutoff. The two tables can have opposite skews for the same query,
so neither scanning all qualifying revisions nor scanning every transaction
ever associated with the account is uniformly cheap.
