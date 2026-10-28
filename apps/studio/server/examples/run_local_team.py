#!/usr/bin/env python3
"""Run the isolated Slice 2 fixture; all credentials/state stay in a private runtime directory."""
import argparse
import json
import os
from pathlib import Path
import secrets
import uuid

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--runtime', required=True)
parser.add_argument('--foundation-runtime', required=True)
parser.add_argument('--binary', required=True)
parser.add_argument('--web-dir', required=True)
parser.add_argument('--port', type=int, default=18790)
parser.add_argument('--agent-port', type=int, default=18791)
parser.add_argument('--revision', default='team-alignment-candidate')
parser.add_argument('--minion-provider', choices=['openshell'], help='Place new team work in thread minions')
args = parser.parse_args()
root = Path(args.runtime).resolve()
root.mkdir(mode=0o700, parents=True, exist_ok=True)
os.chmod(root, 0o700)
config_path = root / 'service.json'
if not config_path.exists():
    config = {'organization': str(uuid.uuid4()), 'smoke_token': secrets.token_urlsafe(32)}
    fd = os.open(config_path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, 'w') as output:
        json.dump(config, output)
config = json.loads(config_path.read_text())
foundation = Path(args.foundation_runtime).resolve()
environment = dict(os.environ)
for name in ['knowledge-env.json', 'mcp-service.env.json']:
    environment.update(json.loads((foundation / name).read_text()))
environment.update({
    'SYSTEM_TEAM_FIXTURE_DIR': str(root / 'fixture'),
    'FOUNDRY_ADAM_SERVICE_SECRET': environment['ADAM_FOUNDRY_SERVICE_SECRET'],
    'FOUNDRY_ADAM_URL': f'http://127.0.0.1:{args.agent_port}',
    'SYSTEM_TEAM_BIND': f'127.0.0.1:{args.port}',
    'SYSTEM_TEAM_AGENT_ORIGIN': f'http://127.0.0.1:{args.agent_port}',
    'SYSTEM_TEAM_PUBLIC_ORIGIN': f'http://localhost:{args.port}',
    'FOUNDRY_BOOTSTRAP_ORGANIZATION_ID': config['organization'],
    'FOUNDRY_SMOKE_TOKEN': config['smoke_token'],
    'FOUNDRY_WEB_DIR': str(Path(args.web_dir).resolve()),
    'FOUNDRY_ORGANIZATION_EXECUTION_JSON': json.dumps({config['organization']: {
        'tenantId': 'local-team', 'projectId': 'coordination',
        'runtimeUrl': f'http://127.0.0.1:{args.agent_port}',
        'applicationId': 'system-agent', 'revision': args.revision
    }}),
})
if args.minion_provider:
    environment['FOUNDRY_TEAM_MINION_PROVIDER'] = args.minion_provider
# The same organization execution identity, without a runtime URL, for minions.
execution = root / 'execution.json'
if not execution.exists():
    execution.write_text(json.dumps({config['organization']: {
        'tenantId': 'local-team', 'projectId': 'coordination',
        'applicationId': 'system-agent', 'revision': args.revision}}))
    execution.chmod(0o600)
os.execve(str(Path(args.binary).resolve()), [args.binary], environment)
