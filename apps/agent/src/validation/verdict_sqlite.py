# Read the disposable oss-verdict store before its directory is removed.
import json
from pathlib import Path
import sqlite3
import sys

# The CLI has exited. Some SQLite builds still try to open WAL sidecars on
# read-only connections. A checkpointed, disposable file needs neither one.
database = Path(sys.argv[1]).resolve()
wal = Path(str(database) + "-wal")
options = "mode=ro" if wal.exists() and wal.stat().st_size else "mode=ro&immutable=1"
connection = sqlite3.connect(f"{database.as_uri()}?{options}", uri=True)
connection.row_factory = sqlite3.Row
reports = []
for verdict in connection.execute("SELECT * FROM verdicts ORDER BY id"):
    verdict = dict(verdict)
    contract = dict(connection.execute("SELECT * FROM eval_contracts WHERE id=?", (verdict['contract_id'],)).fetchone())
    contract['obligations'] = json.loads(contract['obligations'])
    verdict['obligations'] = []
    for item in connection.execute("SELECT obligation_id,state,evidence_ids,reason FROM verdict_obligations WHERE verdict_id=? ORDER BY id", (verdict['id'],)):
        item = dict(item)
        item['evidence_ids'] = json.loads(item['evidence_ids'])
        verdict['obligations'].append(item)
    evidence = []
    for item in connection.execute("SELECT * FROM evidence WHERE contract_id=? AND artifact_digest=? ORDER BY id", (contract['id'], verdict['artifact_digest'])):
        item = dict(item)
        item['observation'] = json.loads(item['observation'])
        item['limitations'] = json.loads(item['limitations'])
        evidence.append(item)
    reports.append({'contract': contract, 'verdict': verdict, 'evidence': evidence})
print(json.dumps(reports, separators=(',', ':')))
