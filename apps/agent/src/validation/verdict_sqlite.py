# Read the disposable oss-verdict store before its directory is removed.
import json
import sqlite3
import sys

connection = sqlite3.connect(f"file:{sys.argv[1]}?mode=ro", uri=True)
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
