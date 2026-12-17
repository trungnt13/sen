def balance(db, acct, as_of=None):
    cutoff = (1 << 63) - 1 if as_of is None else as_of
    candidates = []
    for table in ("archive", "ledger"):
        count = db.execute(
            f"""
            SELECT count(*) FROM (
              SELECT 1 FROM {table} INDEXED BY {table}_asof
              WHERE acct=?1 AND revision<=?2 LIMIT 256
            )
            """,
            (acct, cutoff),
        ).fetchone()[0]
        if count < 256:
            candidates.append(f"""
              SELECT txn FROM {table} INDEXED BY {table}_asof
              WHERE acct=?1 AND revision<=?2
            """)
        else:
            candidates.append(f"""
              SELECT txn FROM (
                WITH RECURSIVE ids(txn) AS (
                  SELECT (SELECT txn FROM {table}
                          WHERE acct=?1 ORDER BY txn LIMIT 1)
                  UNION ALL
                  SELECT (SELECT txn FROM {table}
                          WHERE acct=?1 AND txn>ids.txn ORDER BY txn LIMIT 1)
                  FROM ids WHERE txn IS NOT NULL
                )
                SELECT txn FROM ids WHERE txn IS NOT NULL
              )
            """)
    union = " UNION ".join(candidates)
    return db.execute(
        f"""
        WITH candidates AS ({union})
        SELECT coalesce(sum(CASE
          WHEN l.revision>=a.revision OR a.revision IS NULL THEN
            CASE WHEN l.acct=?1 AND l.void=0 THEN l.delta ELSE 0 END
          ELSE
            CASE WHEN a.acct=?1 AND a.void=0 THEN a.delta ELSE 0 END
          END), 0)
        FROM candidates AS c
        LEFT JOIN archive AS a ON a.rowid=(
          SELECT rowid FROM archive WHERE txn=c.txn AND revision<=?2
          ORDER BY revision DESC LIMIT 1
        )
        LEFT JOIN ledger AS l ON l.rowid=(
          SELECT rowid FROM ledger WHERE txn=c.txn AND revision<=?2
          ORDER BY revision DESC LIMIT 1
        )
        """,
        (acct, cutoff),
    ).fetchone()[0]
