def balance(db, acct):
    return db.execute(
        "select sum(delta) from ledger_latest where acct=?", (acct,)
    ).fetchone()[0]
