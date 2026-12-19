import sqlite3
import sys
from pathlib import Path

database = Path(sys.argv[1]).resolve().as_uri()
connection = sqlite3.connect(f"{database}?mode=rw", uri=True, timeout=5)
try:
    busy, _, _ = connection.execute("PRAGMA wal_checkpoint(TRUNCATE)").fetchone()
    if busy:
        raise RuntimeError("The frozen contract is still in use")
finally:
    connection.close()
