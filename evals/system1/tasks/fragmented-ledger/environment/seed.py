import sqlite3


def seed(db, size=20000):
    for name in ["ledger", "archive"]:
        db.execute(
            f"create table {name}(txn integer, acct integer, revision integer, delta integer, void integer)"
        )
        db.execute(f"create index {name}_acct on {name}(acct,txn,revision)")
        db.execute(f"create index {name}_asof on {name}(acct,revision,txn)")
        db.execute(f"create unique index {name}_history on {name}(txn,revision)")
    for i in range(28):
        db.execute(f"create table ledger_{i}(txn, acct, revision, delta, void)")
        db.execute(f"insert into ledger_{i} values(1,1,1,1234567,0)")
    db.execute("create view ledger_latest as select * from archive")
    for i in range(size):
        row = (i, i % 241, 1, i % 99 - 32, 0)
        db.execute("insert into archive values (?,?,?,?,?)", row)
        if i % 2:
            db.execute("insert into ledger values (?,?,?,?,?)", row)
        if i % 3:
            db.execute(
                "insert into ledger values (?,?,?,?,?)",
                (i, i % 241, 2, 70 - i % 111, int(i % 7 == 0)),
            )
    db.commit()


if __name__ == "__main__":
    seed(sqlite3.connect("ledger.db"))
