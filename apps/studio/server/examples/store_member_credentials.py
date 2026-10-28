#!/usr/bin/env python3
"""Store one member's coding subscriptions for local thread minions (ADR 0006).

Claude: paste a `claude setup-token` token (hidden input). It becomes a
host-side OpenShell provider; sandboxes only ever see a placeholder.
Codex: give the path of an auth.json from a throwaway CODEX_HOME sign-in
(`CODEX_HOME=$(mktemp -d) codex login`). It is copied privately and uploaded
into a thread sandbox once, because Codex refreshes its own tokens.
Nothing is printed, logged or placed on a command line.
"""
import argparse
import getpass
import json
import os
from pathlib import Path
import shutil
import subprocess


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--runtime', type=Path, required=True)
    parser.add_argument('--foundation-runtime', type=Path, required=True)
    parser.add_argument('--openshell-cli', type=Path, required=True)
    parser.add_argument('--member', choices=['founder', 'teammate'], required=True)
    parser.add_argument('--claude', action='store_true', help='Prompt for a Claude setup-token')
    parser.add_argument('--codex-auth', type=Path, help='auth.json from a throwaway CODEX_HOME')
    parser.add_argument('--gateway', default='local-foundation', help='Registered OpenShell gateway name')
    args = parser.parse_args()
    root = args.runtime.resolve()
    clients = json.loads((root / 'fixture/clients.json').read_text())['clients']
    actor = clients[0 if args.member == 'founder' else 1]['actor']
    foundation = args.foundation_runtime.resolve()
    env = {'PATH': '/usr/bin:/bin', 'XDG_CONFIG_HOME': str(foundation / 'config'),
           'XDG_STATE_HOME': str(foundation / 'state'), 'OPENSHELL_LOCAL_TLS_DIR': str(foundation / 'tls')}
    cli = [str(args.openshell_cli.resolve()), '--color', 'never', '-g', args.gateway]
    if args.claude:
        profile = Path(__file__).resolve().parent / 'thread-minion/claude-subscription.profile.yaml'
        listed = subprocess.run(cli + ['profile', 'list'], env=env, capture_output=True, text=True, check=True).stdout
        if 'claude-subscription' not in listed:
            subprocess.run(cli + ['profile', 'import', '--file', str(profile)], env=env, check=True,
                           stdout=subprocess.DEVNULL)
        token = getpass.getpass('Claude setup-token (hidden): ').strip()
        if not token.startswith('sk-ant-oat01-'):
            raise SystemExit('Expected a `claude setup-token` token (sk-ant-oat01-...).')
        name = 'claude-sub-' + actor.replace('-', '')[:12]
        subprocess.run(cli + ['provider', 'delete', name], env=env, capture_output=True)
        # The CLI resolves the value from this process environment, never argv.
        subprocess.run(cli + ['provider', 'create', '--name', name, '--type', 'claude-subscription',
                              '--credential', 'CLAUDE_CODE_OAUTH_TOKEN'],
                       env={**env, 'CLAUDE_CODE_OAUTH_TOKEN': token}, check=True, stdout=subprocess.DEVNULL)
        print(f'Stored Claude subscription provider {name} for the {args.member}.')
    if args.codex_auth:
        data = json.loads(args.codex_auth.read_text())
        if not isinstance(data, dict) or 'tokens' not in data:
            raise SystemExit('Expected a Codex ChatGPT sign-in auth.json.')
        target = root / 'credentials' / actor
        target.mkdir(mode=0o700, parents=True, exist_ok=True)
        fd = os.open(target / 'codex-auth.json', os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(fd, 'w') as out:
            json.dump(data, out)
        print(f'Stored a Codex sign-in for the {args.member}; upload happens once per new thread sandbox.')


if __name__ == '__main__':
    main()
