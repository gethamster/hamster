#!/usr/bin/env python3
"""Let new Local Runs select among each project's granted provider accounts."""
from __future__ import annotations

import argparse
import json
from pathlib import Path
import re
import subprocess

import local_stack

DATA_DIR = '/data/horde'
SCOPED_CONTAINER = 'hamster-local-deliver-1'
ROLES = local_stack.FOUNDRY_EXECUTOR_ROLES

# This probe returns account IDs and nonsecret readiness metadata only. It
# never reads credential values, auth.json, or provider account payloads.
PROBE = '''import json,sqlite3,sys,time,tomllib
from pathlib import Path
project=sys.argv[1]
config=tomllib.loads((Path('/data/horde/projects')/project/'config.toml').read_text())
provider=config['providers']['codex']
db=sqlite3.connect('file:/data/horde/state.sqlite3?mode=ro',uri=True)
rows=db.execute("SELECT a.id,a.provider,a.auth_mode,a.base_url,a.state,a.authenticated,a.concurrency,p.credential_version,p.kind,p.expires_at FROM accounts a JOIN account_grants g ON g.account=a.id JOIN auth_profiles p ON p.account=a.id WHERE g.project=?",(project,)).fetchall()
now=int(time.time())
ready=sorted({r[0] for r in rows if r[1:4]==(provider['kind'],provider['auth_mode'],provider['base_url']) and r[4]=='active' and r[5]==1 and r[6]>0 and r[7]>0 and r[8] and (r[9] is None or r[9]>now)})
print(json.dumps({'ready_account_ids':ready,'project_concurrency':db.execute('SELECT concurrency FROM projects WHERE id=?',(project,)).fetchone()[0]}))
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
    require(process.returncode == 0, 'scoped Local account-pool command failed')
    return process.stdout


def project_snapshot(container: str, project_id: str) -> dict:
    return json.loads(command(container, 'python3', '-c', PROBE, project_id))


def unpin_project(content: str, ready_accounts: list[str], project_id: str) -> str:
    require(len(set(ready_accounts)) >= 2,
            f'{project_id} needs two authenticated granted matching provider accounts')
    sections = list(re.finditer(r'^\[([^]\n]+)\][ \t]*$', content, re.MULTILINE))
    require(sections, f'{project_id} has no project configuration sections')
    head = content[:sections[0].start()]
    slots = re.findall(r'^concurrency[ \t]*=[ \t]*([0-9]+)[ \t]*$', head, re.MULTILINE)
    require(slots == ['1'], f'{project_id} must retain one Local execution slot')
    seen = set()
    result = [head]
    for index, section in enumerate(sections):
        end = sections[index + 1].start() if index + 1 < len(sections) else len(content)
        block = content[section.start():end]
        if section.group(1).startswith('executors.'):
            role = section.group(1).split('.', 1)[1]
            if role in ROLES:
                seen.add(role)
                pins = re.findall(r'^account[ \t]*=[ \t]*"([0-9a-f-]+)"[ \t]*$', block, re.MULTILINE)
                require(len(pins) <= 1 and (not pins or pins[0] in ready_accounts),
                        f'{project_id} {role} account pin is not eligible')
                block = re.sub(r'^account[ \t]*=[ \t]*"[0-9a-f-]+"[ \t]*\n?', '', block,
                               count=1, flags=re.MULTILINE)
        result.append(block)
    require(seen == set(ROLES), f'{project_id} executor roles need reconciliation')
    return ''.join(result)


def configure(container: str, project_id: str, content: str) -> None:
    candidate = f'{DATA_DIR}/private/local-pool-{project_id}.toml'
    command(container, 'python3', '-c', STAGE, candidate, input_text=content)
    command(container, '/usr/local/bin/horde', '--data-dir', DATA_DIR, '--project', project_id,
            'project', 'configure', project_id, '--file', candidate)


def reconcile(state: Path) -> dict:
    state = state.resolve()
    credentials = json.loads((state/'credentials.json').read_text())
    require(credentials.get('scope') == 'local', 'account-pool reconciliation is Local-only')
    with local_stack.state_lease(state):
        container = local_stack.scoped_container('local', 'deliver')
        lock = json.loads((state/'images.json').read_text())['images']['deliver']
        running = local_stack.run(['docker', 'inspect', '--format', '{{.Config.Image}}', container], capture=True)
        require(running == lock, 'deploy the pinned Local Deliver before account-pool reconciliation')
        projects = local_stack.project_map('local')
        plans = {}
        for slug, project_id in projects.items():
            before = project_snapshot(container, project_id)
            require(before['project_concurrency'] == 1, 'Local project concurrency must remain one')
            original = command(container, 'cat', f'{DATA_DIR}/projects/{project_id}/config.toml')
            proposed = unpin_project(original, before['ready_account_ids'], project_id)
            plans[slug] = (project_id, original, proposed, before['ready_account_ids'])
        changed = []
        try:
            for slug, (project_id, original, proposed, accounts) in plans.items():
                if proposed == original:
                    continue
                changed.append(slug)
                # A lost CLI response can follow an applied atomic write; include
                # this project in rollback even when configure reports failure.
                configure(container, project_id, proposed)
                actual = command(container, 'cat', f'{DATA_DIR}/projects/{project_id}/config.toml')
                after = project_snapshot(container, project_id)
                require(actual == proposed and after['project_concurrency'] == 1
                        and set(after['ready_account_ids']) == set(accounts),
                        f'{slug} account-pool configuration did not read back')
        except Exception as failure:
            try:
                for slug in reversed(changed):
                    project_id, original, _, _ = plans[slug]
                    configure(container, project_id, original)
            except Exception as rollback:
                raise RuntimeError('Local account-pool update failed and rollback needs operator repair') from rollback
            raise RuntimeError('Local account-pool update failed; previous project settings restored') from failure
        return {'scope': 'local', 'projects': {slug: {'ready_accounts': len(plan[3]),
                'account_pins_removed': slug in changed, 'project_slots': 1}
                for slug, plan in plans.items()}, 'deliver_restarted': False}


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--state-dir', type=Path, required=True)
    print(json.dumps(reconcile(parser.parse_args().state_dir)))


if __name__ == '__main__':
    try:
        main()
    except (ValueError, OSError, RuntimeError, subprocess.CalledProcessError) as error:
        raise SystemExit(str(error)) from None
