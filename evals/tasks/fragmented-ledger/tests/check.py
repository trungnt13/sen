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
db.commit()
db.execute("pragma query_only=on")
winners = {}
for source in ["archive", "ledger"]:
    for txn, acct, rev, delta, void in db.execute(f"select * from {source}"):
        if txn not in winners or rev >= winners[txn][0]:
            winners[txn] = (rev, acct, 0 if void else delta)
for acct in [1, 11, 45, 177, 89, 222, 999]:
    expected = sum(n for _, a, n in winners.values() if a == acct)
    steps = 0

    def tick():
        global steps
        steps += 100
        return steps >= 50000

    db.set_progress_handler(tick, 100)
    assert balance(db, acct) == expected
    db.set_progress_handler(None, 0)
    print(acct, steps)
