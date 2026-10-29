#!/usr/bin/env python3
"""Launch a local fixture or MCP host with private, externally configured state."""
import argparse
import json
import os
from pathlib import Path

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('component', choices=['fixture', 'mcp'])
parser.add_argument('--runtime', required=True)
parser.add_argument('--binary', required=True)
args = parser.parse_args()
root = Path(args.runtime).resolve()
environment = dict(os.environ)
environment.update(json.loads((root / 'mcp-service.env.json').read_text()))
if args.component == 'fixture':
    environment.update(json.loads((root / 'knowledge-env.json').read_text()))
    environment['SYSTEM_KNOWLEDGE_FIXTURE_DIR'] = str(root / 'knowledge-fixture')
    command = [str(Path(args.binary).resolve())]
else:
    environment.update({'ADAM_FROZEN_ARTIFACTS': '1',
        'ADAM_FOUNDRY_TOOLS_URL': 'http://127.0.0.1:18780',
        'SYSTEM_AGENT_PROFILE': 'local', 'SYSTEM_AGENT_MODEL_PROVIDER': 'anthropic',
        'SYSTEM_AGENT_INTERNAL_SECRET': environment['ADAM_FOUNDRY_SERVICE_SECRET'],
        'SYSTEM_OBSERVATION_SPOOL': str(root / 'observations')})
    command = [str(Path(args.binary).resolve()), 'serve', '--cwd', str(root / 'system-mcp'),
               '--bind', '127.0.0.1:18781', '--no-schedules']
os.execve(command[0], command, environment)
