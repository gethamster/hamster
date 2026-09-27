#!/usr/bin/env python3
"""Restore scoped development profiles without importing provider accounts."""
import json
import os
from pathlib import Path
import re
import sqlite3
import subprocess
import sys
import uuid

DATA_ROOT = Path('/data/horde')
DEFAULT_HOME = Path('/home/horde')
RUSTUP_ROOT = Path('/usr/local/rustup')
TARGET_ROOT = Path('/cache/target')


def private_write(path, content):
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    temporary = path.with_name(path.name + '.new')
    with temporary.open('w') as output:
        temporary.chmod(0o600)
        output.write(content)
    temporary.replace(path)


def link(path, target):
    if path.is_symlink():
        if path.resolve() != target.resolve():
            raise ValueError('Execution profile link points elsewhere; reconcile manually')
        return
    if path.exists():
        if path.is_dir() and not any(path.iterdir()):
            path.rmdir()
        else:
            raise ValueError('Execution profile path already contains data; preserve and reconcile it')
    path.symlink_to(target, target_is_directory=target.is_dir())


def configure_git(home, projects, global_controller=False):
    path = DATA_ROOT / 'private/git/config' if global_controller else home / '.gitconfig'
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    destination = home / '.gitconfig'
    if global_controller and destination.exists() and not destination.is_symlink():
        # Preserve author settings and unrelated scoped configuration before migration.
        subprocess.run(['git', 'config', '--file', str(destination), '--list'], check=True,
                       stdout=subprocess.DEVNULL)
        previous = path.read_text() if path.exists() else ''
        private_write(path, previous + '\n' + destination.read_text())
    for project in projects:
        prefix = 'credential.http://deliver-bridge:8090/git/' + project['slug']
        helper = DATA_ROOT / 'private/git' / project['id'] / 'helper.py'
        for args in (('--replace-all', prefix + '.useHttpPath', 'true'), ('--replace-all', prefix + '.helper', ''),
                     ('--add', prefix + '.helper', '!python3 ' + str(helper))):
            subprocess.run(['git', 'config', '--file', str(path), *args], check=True,
                           stdout=subprocess.DEVNULL)
    path.chmod(0o600)
    if global_controller:
        destination = home / '.gitconfig'
        if destination.exists() and not destination.is_symlink():
            # The validated original configuration is now persisted above.
            destination.unlink()
        link(destination, path)


def configure_codex_cache(codex_home, project):
    path = codex_home / 'config.toml'
    wanted = ['/workspace/' + project['slug'] + '/.git', str(TARGET_ROOT),
              str(DEFAULT_HOME / '.cargo/registry'), str(DEFAULT_HOME / '.cargo/git')]
    existing = path.read_text() if path.exists() else ''
    table = re.search(r'^\[sandbox_workspace_write\]\s*$', existing, re.MULTILINE)
    if not table:
        private_write(path, existing + '\n[sandbox_workspace_write]\nwritable_roots = ' + json.dumps(wanted) + '\n')
        return
    next_table = re.search(r'^\[', existing[table.end():], re.MULTILINE)
    end = table.end() + next_table.start() if next_table else len(existing)
    section = existing[table.end():end]
    roots = re.search(r'^writable_roots\s*=\s*(\[[^\n]*\])\s*$', section, re.MULTILINE)
    if roots:
        values = json.loads(roots.group(1))
        if not isinstance(values, list) or not all(isinstance(value, str) for value in values):
            raise ValueError('Codex cache roots require a string list')
        values = list(dict.fromkeys(values + wanted))
        section = section[:roots.start()] + 'writable_roots = ' + json.dumps(values) + '\n' + section[roots.end():]
    else:
        if 'writable_roots' in section:
            raise ValueError('Existing multiline Codex cache roots need explicit reconciliation')
        section += '\nwritable_roots = ' + json.dumps(wanted) + '\n'
    private_write(path, existing[:table.end()] + section + existing[end:])


def development_home(home, projects, controller=False):
    home.mkdir(parents=True, exist_ok=True, mode=0o700)
    link(home / '.rustup', RUSTUP_ROOT)
    cargo = home / '.cargo'
    cargo.mkdir(exist_ok=True, mode=0o700)
    private_write(cargo / 'config.toml', '[build]\ntarget-dir = ' + json.dumps(str(TARGET_ROOT)) + '\n')
    for name in ('registry', 'git'):
        shared = DEFAULT_HOME / '.cargo' / name
        shared.mkdir(parents=True, exist_ok=True)
        if home != DEFAULT_HOME:
            link(cargo / name, shared)
    configure_git(home, projects, global_controller=controller)


def restore():
    profile = DATA_ROOT / 'private/execution.json'
    projects = json.loads(profile.read_text())['projects'] if profile.exists() else []
    development_home(DEFAULT_HOME, projects, controller=True)
    homes = []
    for project in projects:
        accounts = DATA_ROOT / 'projects' / project['id'] / 'accounts'
        known = {account.name for account in accounts.iterdir() if account.is_dir()} if accounts.exists() else set()
        database = DATA_ROOT / 'state.sqlite3'
        if database.exists():
            with sqlite3.connect('file:' + str(database) + '?mode=ro', uri=True) as connection:
                known.update(row[0] for row in connection.execute(
                    'SELECT a.id FROM accounts a JOIN account_grants g ON g.account=a.id '
                    'WHERE g.project=? AND a.state=? AND a.authenticated=1',
                    (project['id'], 'active')))
        for account_id in known:
            try:
                uuid.UUID(account_id)
            except ValueError:
                continue
            account = accounts / account_id
            home = account / 'home'
            development_home(home, [project])
            configure_codex_cache(account / 'codex', project)
            homes.append((home, project))
    return homes


def configure(payload):
    if payload.get('scope') not in ('foundry', 'local'):
        raise ValueError('Execution profile requires a local installation scope')
    metadata = []
    for project in payload['projects']:
        if str(uuid.UUID(project['id'])) != project['id'] or not re.fullmatch(r'[a-z][a-z0-9-]*', project['slug']):
            raise ValueError('Invalid execution project identity')
        token = project['git_proxy_token']
        if not isinstance(token, str) or len(token) < 32 or '\n' in token:
            raise ValueError('Execution profile requires a scoped Git token')
        root = DATA_ROOT / 'private/git' / project['id']
        root.mkdir(parents=True, exist_ok=True, mode=0o700)
        root.chmod(0o700)
        private_write(root / 'token', token)
        helper = '''import sys
from pathlib import Path
fields=dict(line.rstrip("\\n").split("=",1) for line in sys.stdin if "=" in line)
if sys.argv[1:]==["get"] and fields.get("protocol")=="http" and fields.get("host")=="deliver-bridge:8090" and fields.get("path","").rstrip("/")==PATH:
 print("username=horde")
 print("password="+Path(__file__).with_name("token").read_text().strip())
'''.replace('PATH', repr('git/' + project['slug']))
        private_write(root / 'helper.py', helper)
        metadata.append({'id': project['id'], 'slug': project['slug']})
    private_write(DATA_ROOT / 'private/execution.json', json.dumps({'schema_version': 1, 'projects': metadata}))
    return restore()


def verify(homes):
    for home, project in [(DEFAULT_HOME, None)] + homes:
        clean = {'HOME': str(home), 'PATH': os.environ['PATH'], 'GIT_TERMINAL_PROMPT': '0'}
        subprocess.run(['cargo', '--version'], env=clean, check=True, stdout=subprocess.DEVNULL)
        if project:
            subprocess.run(['git', 'ls-remote', 'http://deliver-bridge:8090/git/' + project['slug'],
                            'refs/heads/main'], env=clean, check=True, stdout=subprocess.DEVNULL)
    return {'profiles_verified': len(homes), 'controller_rust_verified': True,
            'provider_accounts_imported': False}


if __name__ == '__main__':
    operation = sys.argv[1]
    if operation == 'configure':
        print(json.dumps(verify(configure(json.load(sys.stdin)))))
    elif operation == 'restore':
        restore()
    else:
        raise SystemExit('unsupported execution profile operation')
