#!/usr/bin/env python3
"""Explicitly seed a new test grant after AUTH-01; never reactivate a revoked grant."""
import argparse
import hashlib
import json
from pathlib import Path
import secrets
import uuid
from qualify_local_knowledge import Probe

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--runtime', required=True)
args = parser.parse_args()
probe = Probe(args)
path = Path(args.runtime) / 'knowledge-fixture/clients.json'
fixture = json.loads(path.read_text())
old = fixture['clients'][0]
old_id = str(uuid.UUID(old['grant']))
assert probe.sql("SELECT revoked_at IS NOT NULL AND token_hash IS NULL FROM agent_connections WHERE id='" + old_id + "';") == 't', 'only replace an explicitly revoked fixture grant'
new_id = str(uuid.uuid4())
token = secrets.token_urlsafe(32)
assert len(token) == 43
fingerprint = hashlib.sha256(token.encode()).hexdigest()
probe.sql("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) SELECT '" + new_id + "',actor_id,org_id,project_id,client_id,label,'" + fingerprint + "',now()+interval '4 hours' FROM agent_connections WHERE id='" + old_id + "';")
backup = path.with_name('clients-revoked-' + old_id + '.json')
backup.write_bytes(path.read_bytes())
backup.chmod(0o600)
fixture['clients'][0] = dict(old, grant=new_id, token=token)
temporary = path.with_suffix('.new')
temporary.write_text(json.dumps(fixture, indent=2) + '\n')
temporary.chmod(0o600)
temporary.replace(path)
print('Created a distinct scoped fixture grant; the old grant remains revoked.')
