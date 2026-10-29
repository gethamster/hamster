#!/usr/bin/env python3
"""Run an actual local product client with a distinct, privately retained member grant."""
import argparse
import datetime
import json
import os
from pathlib import Path
import shutil
import subprocess

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('client', choices=['claude', 'codex'])
parser.add_argument('--runtime', type=Path, required=True)
parser.add_argument('--prompt', required=True)
parser.add_argument('--mcp-url', default='http://127.0.0.1:18791/eve/v1/mcp')
parser.add_argument('--log-name', required=True, help='Fresh filename; existing logs are never overwritten')
args = parser.parse_args()
root = args.runtime.resolve()
repository = Path(__file__).resolve().parents[4]
if root == repository or repository in root.parents:
    parser.error('Runtime and client transcripts must be outside the source repository.')
if Path(args.log_name).name != args.log_name or args.log_name in ['', '.', '..']:
    parser.error('Provide a plain log filename.')
clients = json.loads((root / 'fixture/clients.json').read_text())['clients']
member = clients[0 if args.client == 'claude' else 1]
logs = root / 'client-runs'
logs.mkdir(mode=0o700, exist_ok=True)
log = logs / args.log_name
binary = shutil.which(args.client)
if not binary:
    parser.error('Requested client is not installed or is missing from PATH.')
prompt = ('Act only as a Supabuild product client using system_workflow. '
          'Do not use shell, edit implementation files or delegate. ' + args.prompt)
environment = dict(os.environ)
if args.client == 'claude':
    config = logs / 'claude-mcp.json'
    fd = os.open(config, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, 'w') as file:
        json.dump({'mcpServers': {'supabuild': {'type': 'http',
                  'url': args.mcp_url,
                  'headers': {'Authorization': 'Bearer ' + member['token']}}}}, file)
    command = [binary, '--setting-sources', '', '--tools', '', '--strict-mcp-config',
               '--mcp-config', str(config), '--allowedTools', 'mcp__supabuild__system_workflow',
               '--permission-mode', 'dontAsk', '--no-session-persistence',
               '--output-format', 'stream-json', '--verbose', '-p', prompt]
else:
    environment['SUPABUILD_DEMO_TEAM_TOKEN'] = member['token']
    command = [binary, 'exec', '--ignore-user-config', '--ephemeral', '--skip-git-repo-check',
               '--sandbox', 'read-only', '--disable', 'shell_tool', '--json', '-C', '/tmp',
               '-c', f'mcp_servers.supabuild.url="{args.mcp_url}"',
               '-c', 'mcp_servers.supabuild.bearer_token_env_var="SUPABUILD_DEMO_TEAM_TOKEN"',
               '-c', 'mcp_servers.supabuild.enabled_tools=["system_workflow"]',
               '-c', 'mcp_servers.supabuild.required=true',
               '-c', 'mcp_servers.supabuild.tools.system_workflow.approval_mode="approve"', prompt]
fd = os.open(log, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
with os.fdopen(fd, 'w') as file:
    # Clients wait on an inherited open stdin; product prompts are passed as arguments.
    result = subprocess.run(command, env=environment, stdin=subprocess.DEVNULL, stdout=file, stderr=subprocess.STDOUT)
print(json.dumps({'client': args.client, 'actor': member['actor'], 'exit': result.returncode,
                  'completedAt': datetime.datetime.now(datetime.timezone.utc).isoformat(),
                  'privateLog': str(log), 'acceptance': 'Inspect actual tool results; exit alone is not acceptance.'}))
raise SystemExit(result.returncode)
