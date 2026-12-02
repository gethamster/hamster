#!/usr/bin/env python3
"""Local OpenShell model transport. Provider credentials never leave OpenShell.

Use create once for a fresh named sandbox; relay and forward are long-running
foreground processes. Preserve the private runtime token when reconnecting.
"""
import argparse
import json
import os
from pathlib import Path
import re
import secrets
import subprocess

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('action', choices=['create', 'relay', 'forward'])
parser.add_argument('--runtime', type=Path, required=True)
parser.add_argument('--foundation-runtime', type=Path, required=True)
parser.add_argument('--openshell-cli', type=Path, required=True)
parser.add_argument('--name', default='sb-team-model')
parser.add_argument('--image')
args = parser.parse_args()
root = args.runtime.resolve()
foundation = args.foundation_runtime.resolve()
environment = dict(os.environ, XDG_CONFIG_HOME=str(foundation / 'config'),
                   XDG_STATE_HOME=str(foundation / 'state'),
                   OPENSHELL_LOCAL_TLS_DIR=str(foundation / 'tls'))
base = [str(args.openshell_cli.resolve()), '-g', 'local-foundation']
if not re.fullmatch(r'[a-z][a-z0-9-]{0,18}', args.name):
    parser.error('Use an explicit bounded sandbox name')
if args.action == 'create':
    if not args.image or not re.fullmatch(r'sha256:[a-f0-9]{64}', args.image):
        parser.error('create requires a pinned --image sha256 digest')
    listing = json.loads(subprocess.check_output(base + ['sandbox', 'list', '-o', 'json'], env=environment))
    entries = listing if isinstance(listing, list) else listing['sandboxes']
    if any(item['name'] == args.name for item in entries):
        raise SystemExit('Sandbox already exists; inspect it and use relay/forward to reconnect.')
    root.mkdir(mode=0o700, parents=True, exist_ok=True)
    os.chmod(root, 0o700)
    token = root / 'transport-token'
    if not token.exists():
        fd = os.open(token, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(fd, 'w') as output:
            output.write(secrets.token_urlsafe(32))
    os.chmod(token, 0o600)
    policy = Path(__file__).parent / 'team-model-transport/policy.yaml'
    subprocess.run(base + ['sandbox', 'create', '--name', args.name, '--from', args.image,
                          '--provider', 'anthropic', '--no-auto-providers', '--policy', str(policy.resolve()),
                          '--detach', '--', '/bin/sleep', 'infinity'], env=environment, check=True)
    subprocess.run(base + ['sandbox', 'upload', '--no-git-ignore', args.name,
                          str(token), '/sandbox/transport-token'], env=environment, check=True)
elif args.action == 'relay':
    command = base + ['sandbox', 'exec', args.name, '--no-tty', '--',
                      '/usr/bin/python3', '/usr/local/lib/team-model-transport.py']
    os.execve(base[0], command, environment)
else:
    os.execve(base[0], base + ['forward', 'start', '127.0.0.1:18792', args.name], environment)
