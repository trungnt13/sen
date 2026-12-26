"""Persist trial receipts independently of the shared SQLite index."""

import json
import os
import sqlite3
from contextlib import closing


def write_receipt(path, receipt):
    temporary = path.with_suffix(".tmp")
    with temporary.open("w") as f:
        json.dump(receipt, f)
        f.flush()
        os.fsync(f.fileno())
    temporary.replace(path)
    directory = os.open(path.parent, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(directory)
    finally:
        os.close(directory)


def index(directory, rows, *, timeout):
    """Update the queryable index. Only the receipts decide what must run."""
    with closing(sqlite3.connect(directory.parent / "evals.db", timeout=timeout)) as db:
        db.execute("PRAGMA journal_mode=WAL")
        db.execute("""CREATE TABLE IF NOT EXISTS attempts (
            run TEXT, task TEXT, variant INTEGER, settings TEXT, status TEXT,
            seconds REAL, cost REAL, added INTEGER, complexity INTEGER,
            checksum TEXT, trial TEXT, repeat INTEGER, position INTEGER, metadata TEXT,
            PRIMARY KEY(run,task,repeat,variant))""")
        with db:
            db.executemany(
                """INSERT OR REPLACE INTO attempts VALUES (
                    :run,:task,:variant,:settings,:status,:seconds,:cost,:added,
                    :complexity,:checksum,:trial,:repeat,:position,:metadata)""",
                (r | {"metadata": json.dumps(r["metadata"])} for r in rows),
            )
