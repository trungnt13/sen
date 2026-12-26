"""Persist trial receipts independently of the shared SQLite index."""

import asyncio
import json
import os
import sqlite3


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


async def execute_sql(db, statement, params=()):
    # SQLite's blocking busy timeout would stall the other Harbor coroutines.
    for attempt in range(7):
        try:
            with db:
                return db.execute(statement, params)
        except sqlite3.OperationalError as exc:
            if attempt == 6 or exc.sqlite_errorcode & 0xFF not in (
                sqlite3.SQLITE_BUSY,
                sqlite3.SQLITE_LOCKED,
            ):
                raise
        await asyncio.sleep(0.05 * 2**attempt)
