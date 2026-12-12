def balance(db, acct):
    return db.execute(
        """
        WITH combined AS (
          SELECT *, 1 AS priority FROM ledger WHERE acct=?1
          UNION ALL SELECT *, 0 FROM archive WHERE acct=?1
        ), ranked AS (
          SELECT *, row_number() OVER (PARTITION BY txn ORDER BY revision DESC,priority DESC) AS pos
          FROM combined
        )
        SELECT coalesce(sum(delta),0) FROM ranked WHERE pos=1 AND NOT void
    """,
        (acct,),
    ).fetchone()[0]
