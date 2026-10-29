#!/usr/bin/env python3
"""Compile or serve the actual Chief with isolated, externally retained local state."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('action', choices=['compile', 'serve'])
parser.add_argument('--runtime', required=True)
parser.add_argument('--foundation-runtime', required=True)
parser.add_argument('--binary', required=True)
parser.add_argument('--source', required=True)
parser.add_argument('--openshell-cli', required=True)
parser.add_argument('--workspace-image', required=True)
parser.add_argument('--port', type=int, default=18791)
parser.add_argument('--system-port', type=int, default=18790)
parser.add_argument('--revision', default='team-alignment-candidate')
parser.add_argument('--transport-token', type=Path, help='Defaults to RUNTIME/transport-token')
parser.add_argument('--compatible-deployment', action='append', default=[], help='Operator-reviewed exact prior Adam deployment ID; repeat for each compatible retained version')
args = parser.parse_args()
root = Path(args.runtime).resolve()
foundation = Path(args.foundation_runtime).resolve()
config = json.loads((root / 'service.json').read_text())
environment = dict(os.environ)
environment['ADAM_COMPATIBLE_DEPLOYMENTS_JSON'] = json.dumps(args.compatible_deployment)
environment.update(json.loads((foundation / 'mcp-service.env.json').read_text()))
origin = f'http://127.0.0.1:{args.port}'
environment.update({
    'ADAM_FOUNDRY_TOOLS_URL': f'http://127.0.0.1:{args.system_port}',
    'ADAM_PUBLIC_URL': origin,
    'ADAM_FOUNDRY_ORGANIZATION_EXECUTION_JSON': json.dumps({config['organization']: {
        'tenantId': 'local-team', 'projectId': 'coordination',
        'applicationId': 'system-agent', 'revision': args.revision
    }}),
    'SYSTEM_AGENT_PROFILE': 'local', 'SYSTEM_AGENT_MODEL_PROVIDER': 'anthropic',
    'SYSTEM_AGENT_MODEL_ID': 'claude-sonnet-5',
    'SYSTEM_AGENT_ANTHROPIC_LOCAL_ENDPOINT': 'http://127.0.0.1:18792/v1',
    'SYSTEM_ANTHROPIC_TRANSPORT_TOKEN': (args.transport_token or root / 'transport-token').read_text().strip(),
    'SYSTEM_AGENT_SANDBOX_BACKEND': 'openshell',
    'SYSTEM_OPENSHELL_CLI': str(Path(args.openshell_cli).resolve()),
    'SYSTEM_OPENSHELL_GATEWAY': 'local-foundation',
    'SYSTEM_OPENSHELL_CONFIG_HOME': str(foundation / 'config'),
    'SYSTEM_OPENSHELL_STATE_HOME': str(foundation / 'state'),
    'SYSTEM_OPENSHELL_TLS_DIR': str(foundation / 'tls'),
    'SYSTEM_OPENSHELL_IMAGE': args.workspace_image,
    'SYSTEM_OBSERVATION_SPOOL': str(root / 'observations'),
    'SYSTEM_AGENT_INTERNAL_SECRET': environment['ADAM_FOUNDRY_SERVICE_SECRET'],
})
binary = str(Path(args.binary).resolve())
source = Path(args.source).resolve()
work = root / 'chief'
work.mkdir(mode=0o700, exist_ok=True)
if args.action == 'compile':
    subprocess.run([binary, 'adam-compile', str(source)], env=environment, check=True)
    shutil.copytree(source / '.adam', work / '.adam', dirs_exist_ok=True)
else:
    environment['ADAM_FROZEN_ARTIFACTS'] = '1'
    os.execve(binary, [binary, 'serve', '--cwd', str(work), '--bind', f'127.0.0.1:{args.port}', '--public-url', origin, '--no-schedules'], environment)
