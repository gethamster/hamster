#!/usr/bin/env python3
"""Activate Foundry's granted-account pool after a second login is enrolled."""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile

import local_stack

PROJECT = local_stack.project_map('foundry')['system']
DATA_DIR = '/data/horde'
CONFIG = f'{DATA_DIR}/projects/{PROJECT}/config.toml'
CANDIDATE = f'{DATA_DIR}/private/foundry-pool-candidate.toml'

# Only aggregate account metadata leaves the container. Credential material is
# never queried, read, or sent through this operator command.
SNAPSHOT = r'''import json,os,sqlite3,sys,time,tomllib
from pathlib import Path
project=sys.argv[1]
settings=tomllib.loads(Path('/data/horde/projects/'+project+'/config.toml').read_text())
provider=settings['providers']['codex']
db=sqlite3.connect('file:/data/horde/state.sqlite3?mode=ro',uri=True)
rows=db.execute(''' + '"""' + r'''SELECT a.id,a.provider,a.auth_mode,a.base_url,a.state,a.authenticated,a.concurrency,
 p.credential_version,p.kind,p.expires_at
 FROM accounts a JOIN account_grants g ON g.account=a.id
 JOIN auth_profiles p ON p.account=a.id WHERE g.project=?''' + '"""' + r''',(project,)).fetchall()
now=int(time.time())
ready=[row[0] for row in rows if row[1:4]==(provider['kind'],provider['auth_mode'],provider['base_url'])
 and row[4]=='active' and row[5]==1 and row[6]>0 and row[7]>0 and row[8]
 and (row[9] is None or row[9]>now)]
print(json.dumps({'ready_account_ids':sorted(set(ready)),
 'project_concurrency':db.execute('SELECT concurrency FROM projects WHERE id=?',(project,)).fetchone()[0],
 'active_attempts':db.execute("SELECT count(*) FROM attempts WHERE state IN ('running','uncertain')").fetchone()[0],
 'unsettled_reservations':db.execute("SELECT count(*) FROM account_reservations WHERE state IN ('active','uncertain','revoked')").fetchone()[0],
 'unsettled_allocations':db.execute("SELECT count(*) FROM account_allocations WHERE state IN ('active','uncertain','revoked')").fetchone()[0],
 'draining':db.execute("SELECT value FROM runtime_settings WHERE key='draining'").fetchone(),
 'runtime_limit_override':db.execute("SELECT value FROM runtime_settings WHERE key='concurrency'").fetchone(),
 'runtime_env_concurrency':os.environ.get('HORDE_CONCURRENCY')}))
'''

STAGE = '''import os,sys,tempfile
from pathlib import Path
p=Path(sys.argv[1]); fd,name=tempfile.mkstemp(prefix=p.name+'.',dir=p.parent)
try:
 os.fchmod(fd,0o600)
 with os.fdopen(fd,'w') as output:
  output.write(sys.stdin.read()); output.flush(); os.fsync(output.fileno())
 os.replace(name,p)
finally:
 if os.path.exists(name):os.unlink(name)
'''


def require(condition: bool, message: str) -> None:
    if not condition:
        raise ValueError(message)


def command(container: str, *args: str, input_text: str | None = None) -> str:
    process = subprocess.run(['docker', 'exec', *(['-i'] if input_text is not None else []),
                              container, *args], input=input_text, text=True, capture_output=True)
    require(process.returncode == 0, 'scoped Foundry runtime command failed')
    return process.stdout


def snapshot(container: str) -> dict:
    return json.loads(command(container, 'python3', '-c', SNAPSHOT, PROJECT))


def ready(snapshot_value: dict) -> list[str]:
    accounts = snapshot_value['ready_account_ids']
    require(len(set(accounts)) >= 2, 'Foundry needs two active authenticated granted Codex accounts with valid profiles')
    require(snapshot_value['active_attempts'] == 0 and snapshot_value['unsettled_reservations'] == 0
            and snapshot_value['unsettled_allocations'] == 0,
            'Foundry has running or unsettled work; wait for quiescence')
    require(snapshot_value['project_concurrency'] in (1, 2), 'Foundry project concurrency needs reconciliation')
    require(snapshot_value['runtime_limit_override'] in (None, ['2']),
            'Foundry runtime concurrency override needs reconciliation')
    return accounts


def atomic_private(path: Path, content: str) -> None:
    fd, temporary = tempfile.mkstemp(prefix=path.name+'.', dir=path.parent)
    try:
        os.fchmod(fd, 0o600)
        with os.fdopen(fd, 'w') as output:
            output.write(content)
            output.flush()
            os.fsync(output.fileno())
        os.replace(temporary, path)
        directory = os.open(path.parent, os.O_RDONLY)
        try:
            os.fsync(directory)
        finally:
            os.close(directory)
    finally:
        if os.path.exists(temporary):
            os.unlink(temporary)


def env_slots(content: str, slots: int) -> str:
    import re
    pattern = r"^HORDE_CONCURRENCY='([12])'$"
    values = re.findall(pattern, content, re.MULTILINE)
    require(len(values) == 1, 'Foundry Deliver concurrency env needs reconciliation')
    return re.sub(pattern, "HORDE_CONCURRENCY='"+str(slots)+"'", content,
                  count=1, flags=re.MULTILINE)


def horde(container: str, *args: str) -> None:
    command(container, '/usr/local/bin/horde', '--data-dir', DATA_DIR,
            '--project', PROJECT, *args)


def project_configure(container: str, content: str) -> None:
    command(container, 'python3', '-c', STAGE, CANDIDATE, input_text=content)
    horde(container, 'project', 'configure', PROJECT, '--file', CANDIDATE)


def project_update(container: str, slots: int) -> None:
    horde(container, 'project', 'update', PROJECT, '--concurrency', str(slots))


def restart_deliver(state: Path) -> str:
    local_stack.run(local_stack.compose_command('foundry', state) +
                    ['up', '-d', '--no-deps', '--no-build', '--pull', 'never', '--force-recreate', 'deliver'])
    return local_stack.scoped_container('foundry', 'deliver')


def activate(state: Path) -> dict:
    state = state.resolve()
    credentials = json.loads((state/'credentials.json').read_text())
    require(credentials.get('scope') == 'foundry', 'pool activation is Foundry-only')
    with local_stack.state_lease(state):
        container = local_stack.scoped_container('foundry', 'deliver')
        lock = json.loads((state/'images.json').read_text())
        pinned = local_stack.run(['docker', 'inspect', '--format', '{{.Config.Image}}', container], capture=True)
        require(pinned == lock['images']['deliver'], 'deploy the reviewed Foundry Deliver image before pooling')
        before = snapshot(container)
        accounts = ready(before)
        original = command(container, 'cat', CONFIG)
        proposed = local_stack.foundry_pool_config(original, accounts)
        env_path = state/'config/deliver.env'
        original_env = env_path.read_text()
        proposed_env = env_slots(original_env, 2)
        old_manifest = (state/'compose.json').read_text()
        if (before['project_concurrency'] == 2 and before['runtime_env_concurrency'] == '2'
                and original == proposed and original_env == proposed_env):
            return {'scope': 'foundry', 'account_count': len(accounts), 'project_slots': 2,
                    'runtime_slots': 2, 'deliver_restarted': False, 'local_unchanged': True}
        was_draining = before['draining'] == ['true']
        horde(container, 'runtime', 'drain')
        changed = False
        try:
            current = snapshot(container)
            require(current['active_attempts'] == 0 and current['unsettled_reservations'] == 0
                    and current['unsettled_allocations'] == 0,
                    'Foundry became active during pool activation')
            require(set(ready(current)) == set(accounts), 'Foundry ready account set changed')
            project_configure(container, proposed)
            changed = True
            project_update(container, 2)
            atomic_private(env_path, proposed_env)
            manifest = local_stack.render('foundry', state, lock)
            atomic_private(state/'compose.json', json.dumps(manifest, indent=2)+'\n')
            container = restart_deliver(state)
            final = snapshot(container)
            require(final['project_concurrency'] == 2 and set(ready(final)) == set(accounts),
                    'Foundry pool did not survive targeted restart')
            require(final['runtime_env_concurrency'] == '2' and command(container, 'cat', CONFIG) == proposed,
                    'Foundry pool configuration differs after restart')
            require(local_stack.run(['docker', 'inspect', '--format', '{{.Config.Image}}', container],
                                    capture=True) == lock['images']['deliver'], 'Foundry Deliver image changed')
            if not was_draining:
                horde(container, 'runtime', 'resume')
            return {'scope': 'foundry', 'account_count': len(accounts), 'project_slots': 2,
                    'runtime_slots': 2, 'deliver_restarted': True, 'local_unchanged': True}
        except Exception as failure:
            if changed:
                try:
                    try:
                        container = local_stack.scoped_container('foundry', 'deliver')
                    except ValueError:
                        container = restart_deliver(state)
                    project_configure(container, original)
                    project_update(container, before['project_concurrency'])
                    atomic_private(env_path, original_env)
                    atomic_private(state/'compose.json', old_manifest)
                    container = restart_deliver(state)
                    if not was_draining:
                        horde(container, 'runtime', 'resume')
                except Exception as rollback:
                    raise RuntimeError('Foundry pool activation failed and rollback needs operator repair; runtime remains drained') from rollback
            elif not was_draining:
                horde(container, 'runtime', 'resume')
            raise RuntimeError('Foundry pool activation failed; original configuration restored') from failure


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--state-dir', type=Path, required=True)
    args = parser.parse_args()
    print(json.dumps(activate(args.state_dir)))


if __name__ == '__main__':
    try:
        main()
    except (ValueError, OSError, subprocess.CalledProcessError, RuntimeError) as error:
        raise SystemExit(str(error)) from None
