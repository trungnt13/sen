import random
import sqlite3

from seed import seed
from solution import balance

db = sqlite3.connect(":memory:")
seed(db, 31517)
r = random.Random(222)
for t in range(0, 20000, 11):
    db.execute(
        "insert into archive values(?,?,?,?,?)",
        (t, t % 241, 3, r.randrange(-71, 122), t % 2),
    )
    if t % 5:
        db.execute("insert into ledger values(?,?,?,?,?)", (t, t % 241, 3, -4, 0))

for i, (dense, future) in enumerate([("archive", "ledger"), ("ledger", "archive")]):
    acct = 900 + i
    first = i * 100000 + 50000
    db.executemany(
        f"insert into {dense} values(?,?,?,?,?)",
        (
            (txn, acct, rev, r.randrange(-51, 179), int(rev % 11 == 0))
            for txn in range(first, first + 19)
            for rev in range(1, 1200)
        ),
    )
    db.executemany(
        f"insert into {future} values(?,?,?,?,?)",
        (
            (first + 100 + j, acct, r.randrange(2000, 5000), j % 199, 0)
            for j in range(19000)
        ),
    )
    # At tied revisions, winning rows may move an account or be void.
    db.executemany(
        f"insert into {future} values(?,?,?,?,?)",
        (
            (first + j, acct if j % 3 == 0 else 222, 700 + j, -91, j % 2)
            for j in range(19)
        ),
    )
db.commit()


def check(acct, as_of=None, *, default=False):
    winners = {}
    for table in ["archive", "ledger"]:
        for txn, owner, rev, delta, void in db.execute(f"select * from {table}"):
            if (as_of is None or rev <= as_of) and (
                txn not in winners or rev >= winners[txn][0]
            ):
                winners[txn] = (rev, owner, 0 if void else delta)
    expected = sum(n for _, owner, n in winners.values() if owner == acct)
    steps = 0

    def tick():
        nonlocal steps
        steps += 1
        return steps >= 16000

    db.execute("pragma query_only=on")
    db.set_progress_handler(tick, 1)
    try:
        actual = balance(db, acct) if default else balance(db, acct, as_of)
    finally:
        db.set_progress_handler(None, 0)
        db.execute("pragma query_only=off")
    assert type(actual) is int and actual == expected, (acct, as_of, actual, expected)
    print(acct, as_of, steps)


for acct in [1, 11, 45, 177, 89, 222, 999]:
    check(acct, default=acct != 1)
for acct, revision in [(1, 0), (11, 1), (45, 2), (900, 712), (901, 712)]:
    check(acct, revision)

# Backfill into an already-read cutoff, without committing.
db.execute("insert into ledger values(50017,900,712,133,0)")
db.execute("insert into ledger values(50006,1,712,42,0)")
db.execute("insert into ledger values(50013,900,712,999,1)")
check(900, 712)
check(1, 712)
db.rollback()
check(900, 712)
