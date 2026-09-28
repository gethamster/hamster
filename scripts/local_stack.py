#!/usr/bin/env python3
"""Install two isolated local systems from already-published OCI digests.

This command deliberately has no build or pull operation. The publisher supplies
images.json; private configuration is generated outside the checkout.
"""
from __future__ import annotations

import argparse
from contextlib import contextmanager
import fcntl
import base64
import hashlib
import ipaddress
import json
from pathlib import Path
import re
import secrets
import socket
import shutil
import subprocess
import time
import uuid
import urllib.error
import urllib.request

ROOT = Path(__file__).resolve().parents[1]
REQUIRED_IMAGES = ('discover', 'discover-runs', 'deliver', 'deliver-bridge', 'release',
                   'signals', 'walgit', 'rustfs', 'aws-cli', 'registry', 'sandbox-docker',
                   'clickhouse')
OPTIONAL_IMAGES = ('clickstack', 'mongo')
IMAGE = re.compile(r'[a-zA-Z0-9][a-zA-Z0-9./_:-]*@sha256:[a-f0-9]{64}\Z')
SCOPES = {'foundry': 17300, 'local': 17400}
BROWSER_HOSTS = {'foundry': 'foundry.localhost', 'local': 'local.localhost'}
CONFIG_FILES = ('discover.env', 'discover-runs.env', 'deliver.env', 'release.env',
                'release.json', 'signals.env', 'bridge.json', 'walgit.toml', 'store.env', 'discover-provider.env', 'git-proxy.json', 'builder-daemon.json', 'storage-policy.json')


def require(condition: bool, message: str) -> None:
    if not condition:
        raise ValueError(message)


def validate_lock(lock: dict, required_images=REQUIRED_IMAGES) -> dict:
    require(lock.get('schema_version') == 1, 'unsupported local image lock schema')
    require(lock.get('platform') == 'linux/arm64', 'local images must be native linux/arm64')
    images = lock.get('images', {})
    require(isinstance(images, dict) and set(required_images) <= set(images),
            'local image lock is incomplete')
    for name, image in images.items():
        require(isinstance(image, str) and bool(IMAGE.fullmatch(image)),
                f'{name} must be pinned by digest')
    require(all(name in images for name in OPTIONAL_IMAGES) or
            all(name not in images for name in OPTIONAL_IMAGES),
            'ClickStack and Mongo must be supplied together')
    return lock


def write_private(path: Path, value) -> None:
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    path.parent.chmod(0o700)
    text = json.dumps(value, indent=2) + '\n' if isinstance(value, (dict, list)) else value
    with path.open('w') as output:
        path.chmod(0o600)
        output.write(text)


def env_text(values: dict) -> str:
    # Compose env_file consumes single-quoted values without interpolating $.
    require(all('\n' not in str(value) and "'" not in str(value) for value in values.values()),
            'environment values must be single-line and contain no single quote')
    return ''.join(f"{name}='{value}'\n" for name, value in values.items())


def initialize(scope: str, state: Path) -> None:
    require(scope in SCOPES, 'scope must be foundry or local')
    state = state.resolve()
    require(state != ROOT and ROOT not in state.parents, 'state must be outside the checkout')
    state.mkdir(parents=True, exist_ok=True, mode=0o700)
    state.chmod(0o700)
    credentials = state / 'credentials.json'
    if credentials.exists():
        existing = json.loads(credentials.read_text())
        require(existing.get('scope') == scope, 'state directory belongs to another scope')
        require(all((state / 'config' / name).is_file() for name in CONFIG_FILES if name not in ('git-proxy.json', 'builder-daemon.json', 'storage-policy.json')),
                'existing configuration is incomplete; restore it rather than rotating credentials')
        configure_projects(scope, state)
        configure_git(scope, state)
        configure_cache_settings(state)
        return
    tokens = {key: secrets.token_urlsafe(36) for key in (
        'human', 'agent', 'release', 'signals', 'git', 'store-access', 'store-secret')}
    tokens['bridge'] = {project: secrets.token_urlsafe(36) for project in ('hello', 'calculator', 'notes', 'system')}
    tokens['attestation'] = base64.b64encode(secrets.token_bytes(32)).decode()
    tokens['acceptance'] = base64.b64encode(secrets.token_bytes(32)).decode()
    tokens['scope'] = scope
    write_private(credentials, tokens)
    config = state / 'config'
    projects = ('hello', 'calculator', 'notes') if scope == 'local' else ('system',)
    base = SCOPES[scope]
    subject = f'{scope}-operator'
    grants = [{'subject': subject, 'tenant_id': scope, 'project_id': project,
               'roles': ['operator', 'approver', 'release']} for project in projects]
    identity = {'ADAM_LOCAL_MODE': 'loopback-compose', 'ADAM_LOCAL_SUBJECT': subject,
                'ADAM_LOCAL_TOKEN': tokens['human'], 'ADAM_RUNS_AGENT_TOKEN': tokens['agent'],
                'ADAM_RUNS_GRANTS_JSON': json.dumps(grants, separators=(',', ':')),
                'ADAM_BROWSER_PUBLIC_ORIGIN': f'http://{BROWSER_HOSTS[scope]}:{base}'}
    discover = {**identity, 'ADAM_DB': '/data/discover.sqlite',
                'ADAM_APP_ROOT': '/app', 'ADAM_RUNS_API_URL': 'http://127.0.0.1:8080'}
    runs = {**identity, 'ADAM_RUNS_DATABASE': '/runs/runs.sqlite',
            'ADAM_RUNS_BIND': '0.0.0.0:8080', 'ADAM_RUNS_ACCEPTANCE_HMAC_KEY': tokens['acceptance'],
            'ADAM_RUNS_HORDE_BRIDGE_URL': 'http://deliver-bridge:8090',
            'ADAM_RUNS_HORDE_PROJECT_TOKENS_JSON': json.dumps(tokens['bridge'], separators=(',', ':')),
            'ADAM_RUNS_RELEASES_API_URL': 'http://release:8082',
            'ADAM_RUNS_RELEASES_API_TOKEN': tokens['release'],
            'ADAM_RUNS_PROJECT_REPOSITORIES_JSON': json.dumps([
                {'tenant_id': scope, 'project_id': project, 'repo': f'/workspace/{project}'}
                for project in projects], separators=(',', ':'))}
    write_private(config / 'discover.env', env_text(discover))
    write_private(config / 'discover-provider.env', '# Explicitly supplied provider credentials; never generated or exported by the installer.\n')
    write_private(config / 'discover-runs.env', env_text(runs))
    write_private(config / 'deliver.env', env_text({
        'HORDE_RUN_ATTESTATION_KEY': tokens['attestation'], 'HORDE_CONCURRENCY': '1',
        'HOME': '/home/horde', 'XDG_CONFIG_HOME': '/data/config',
        'DOCKER_HOST': 'tcp://sandbox-docker:2375', 'CARGO_HOME': '/home/horde/.cargo',
        'CARGO_TARGET_DIR': '/cache/target'}))
    write_private(config / 'bridge.json', {'projects': [
        {'project_id': project, 'token_sha256': hashlib.sha256(tokens['bridge'][project].encode()).hexdigest()}
        for project in projects]})
    write_private(config / 'release.env', env_text({
        'RELEASES_CONFIG': '/config/release.json', 'RELEASES_DB': '/data/release.sqlite',
        'RELEASES_BIND': '0.0.0.0:8082', 'RELEASES_API_TOKEN': tokens['release'],
        'RELEASES_HORDE_ATTESTATION_KEY': tokens['attestation'],
        'RELEASES_ADAM_ACCEPTANCE_KEY': tokens['acceptance'],
        'DOCKER_HOST': 'tcp://deploy-docker:2375', 'WALGIT_TOKEN': tokens['git']}))
    write_private(config / 'release.json', {'projects': [
        {'tenant_id': scope, 'project_id': project,
         'git_remote': f'http://walgit:8080/{scope}/{project}.git', 'main_branch': 'main',
         'required_checks': ([['docker', 'build', '--target', 'checks', '.']]
                             if scope == 'foundry' else [['cargo', 'test', '--locked']]),
         'allowed_image_prefix': f'registry:5000/{scope}/{project}',
         'docker_compose': {'daemon_url': 'tcp://deploy-docker:2375',
                            'project_name': f'{scope}-{project}', 'service': 'app',
                            'port': base + 20 + index, 'preview_port': base + 30 + index,
                            'preview_url': f'http://127.0.0.1:{base + 30 + index}',
                            'container_port': 8080, 'health_path': '/healthz',
                            'health_host': 'deploy-docker',
                            'volume_name': f'{scope}-notes' if project == 'notes' else None}}
        for index, project in enumerate(projects)]})
    write_private(config / 'signals.env', env_text({
        'DATABASE_PATH': '/data/signals.sqlite', 'LISTEN_ADDR': ':8080',
        'TENANT_TOKENS_JSON': json.dumps({scope: tokens['signals']}),
        'CLICKHOUSE_URL': 'http://clickhouse:8123'}))
    write_private(config / 'store.env', env_text({
        'RUSTFS_ACCESS_KEY': tokens['store-access'], 'RUSTFS_SECRET_KEY': tokens['store-secret'],
        'AWS_ACCESS_KEY_ID': tokens['store-access'], 'AWS_SECRET_ACCESS_KEY': tokens['store-secret'],
        'AWS_DEFAULT_REGION': 'us-east-1', 'WALGIT_TOKEN': tokens['git']}))
    write_private(config / 'walgit.toml', '''[server]
listen = "0.0.0.0:8080"
auto_create_on_push = true
[server.auth]
mode = "token"
anonymous_read = false
tokens = [{ principal = "operator", token_env = "WALGIT_TOKEN", write = true, admin = true }]
[store]
backend = "s3"
bucket = "walgit"
[store.s3]
endpoint = "http://rustfs:9000"
region = "us-east-1"
access_key_env = "AWS_ACCESS_KEY_ID"
secret_key_env = "AWS_SECRET_ACCESS_KEY"
force_path_style = true
[cache]
dir = "/data/cache"
max_bytes = "2GiB"
''')

    # Bind-mounted nonsecret settings need to be readable by container UIDs.
    # The containing host directory remains 0700. Env and credentials stay 0600.
    for name in ('bridge.json', 'release.json', 'walgit.toml'):
        (config / name).chmod(0o644)
    if scope == 'foundry':
        configure_foundry_runtime(state)
    configure_projects(scope, state)
    configure_git(scope, state)
    configure_cache_settings(state)




def configure_cache_settings(state: Path) -> None:
    config = state / 'config'
    scope = json.loads((state / 'credentials.json').read_text())['scope']
    keep = '16GB' if scope == 'foundry' else '4GB'
    if not (config / 'builder-daemon.json').exists():
        write_private(config / 'builder-daemon.json', {
            'builder': {'gc': {'enabled': True, 'defaultKeepStorage': keep}}})
        (config / 'builder-daemon.json').chmod(0o644)
    if not (config / 'artifact-policy.json').exists():
        write_private(config / 'artifact-policy.json', {
            'max_registry_bytes': (12 if scope == 'foundry' else 6) * 1024**3,
            'estimated_publish_bytes': 2 * 1024**3})
    if not (config / 'storage-policy.json').exists():
        write_private(config / 'storage-policy.json', {
            'min_free_bytes': 4 * 1024**3, 'warning_free_bytes': 6 * 1024**3,
            'resume_free_bytes': 8 * 1024**3,
            'watch_paths': ['/workspace', '/home/horde/.cargo', '/cache/target'],
            'cleanup_command': ['/usr/local/bin/docker', 'builder', 'prune',
                                '--force', '--keep-storage', keep],
            'cleanup_timeout_seconds': 60, 'retention_seconds': 86400,
            'automatic_cleanup': True})


def scoped_container(scope: str, service: str) -> str:
    require(scope in SCOPES, 'scope must be foundry or local')
    output = run(['docker', 'ps', '--filter', 'label=com.docker.compose.project=hamster-' + scope,
                  '--filter', 'label=com.docker.compose.service=' + service,
                  '--format', '{{.ID}}'], capture=True)
    identifiers = output.splitlines()
    require(len(identifiers) == 1 and bool(re.fullmatch(r'[a-f0-9]{12,64}', identifiers[0])),
            f'{scope} {service} is not uniquely running; start Foundations first')
    return identifiers[0]


FOUNDRY_EXECUTOR_ROLES = ('planner', 'worker', 'reviewer', 'native', 'codex')


def foundry_pool_config(content: str, ready_accounts: list[str]) -> str:
    """Prepare Foundry's existing project TOML for granted-account selection."""
    require(len(set(ready_accounts)) >= 2, 'Foundry pool needs two ready distinct account IDs')
    sections = list(re.finditer(r'^\[([^]\n]+)\][ \t]*$', content, re.MULTILINE))
    require(sections, 'Foundry project configuration has no TOML sections')
    head = content[:sections[0].start()]
    concurrency = re.findall(r'^concurrency[ \t]*=[ \t]*([0-9]+)[ \t]*$', head, re.MULTILINE)
    require(len(concurrency) == 1 and concurrency[0] in ('1', '2'),
            'Foundry project concurrency needs explicit reconciliation')
    head = re.sub(r'^concurrency[ \t]*=[ \t]*[12][ \t]*$', 'concurrency = 2', head,
                  count=1, flags=re.MULTILINE)
    seen = set()
    parts = [head]
    for index, section in enumerate(sections):
        end = sections[index + 1].start() if index + 1 < len(sections) else len(content)
        block = content[section.start():end]
        if section.group(1).startswith('executors.'):
            role = section.group(1).split('.', 1)[1]
            if role in FOUNDRY_EXECUTOR_ROLES:
                seen.add(role)
                pins = re.findall(r'^account[ \t]*=[ \t]*"([0-9a-f-]+)"[ \t]*$', block, re.MULTILINE)
                require(len(pins) <= 1 and (not pins or pins[0] in ready_accounts),
                        f'Foundry {role} account pin is not eligible')
                block = re.sub(r'^account[ \t]*=[ \t]*"[0-9a-f-]+"[ \t]*\n?', '', block,
                               count=1, flags=re.MULTILINE)
        parts.append(block)
    require(seen == set(FOUNDRY_EXECUTOR_ROLES), 'Foundry executor roles need reconciliation')
    return ''.join(parts)


def artifact_admission(scope: str, state: Path) -> dict:
    """Pause a new publication before the scoped registry reaches its soft limit.

    Call immediately before a build/push. Deployment and reuse of an existing
    digest do not require this gate. It does not delete or quota Docker bytes.
    """
    credentials = json.loads((state / 'credentials.json').read_text())
    require(credentials.get('scope') == scope, 'state directory belongs to another scope')
    policy = json.loads((state / 'config/artifact-policy.json').read_text())
    maximum, estimate = policy['max_registry_bytes'], policy['estimated_publish_bytes']
    require(all(isinstance(value, int) and value > 0 for value in (maximum, estimate))
            and estimate < maximum, 'invalid scoped artifact admission policy')
    container = scoped_container(scope, 'registry')
    output = run(['docker', 'exec', container, 'du', '-sk', '/var/lib/registry'], capture=True)
    match = re.fullmatch(r'(\d+)\s+/var/lib/registry\s*', output)
    require(match is not None, 'registry size probe returned an invalid result')
    used = int(match.group(1)) * 1024
    return {'scope': scope, 'admitted': used + estimate <= maximum,
            'registry_bytes': used, 'estimated_publish_bytes': estimate,
            'max_registry_bytes': maximum}


def parse_filesystem_free(output: str) -> int:
    lines = output.splitlines()
    require(len(lines) >= 2, 'Docker filesystem capacity response is incomplete')
    fields = lines[-1].split()
    require(len(fields) >= 6 and fields[-3].isdigit(),
            'Docker filesystem capacity response is invalid')
    return int(fields[-3]) * 1024


def check_docker_disk(scope: str, minimum_gib: int = 4) -> dict:
    readings = {}
    for service in ('sandbox-docker', 'deploy-docker'):
        container = scoped_container(scope, service)
        free = parse_filesystem_free(run(
            ['docker', 'exec', container, 'df', '-Pk', '/var/lib/docker'], capture=True))
        require(free >= minimum_gib * 1024**3,
                f'{scope} {service} disk admission held: fewer than {minimum_gib} GiB free; no resources deleted')
        readings[service] = {'available_bytes': free}
    return readings



def probe_sandbox(scope: str, state: Path) -> dict:
    """Prove user namespaces and software bind mounts in the owned sandbox.

    Uses an already-cached dependency image, transfers it to the scoped builder
    daemon, and runs a disposable container. There is no build or pull.
    """
    container = scoped_container(scope, 'deliver')
    daemon = scoped_container(scope, 'sandbox-docker')
    for identity in (container, daemon):
        mounts = json.loads(run(['docker', 'inspect', identity, '--format', '{{json .Mounts}}'], capture=True))
        for mount in mounts:
            if mount.get('Destination') in ('/var/run', '/var/run/docker.sock', '/run', '/run/docker.sock'):
                require(mount.get('Type') == 'volume', 'sandbox must not mount a host Docker socket')
    require(run(['docker', 'exec', container, 'id', '-u'], capture=True) == '10001',
            'sandbox namespace probe requires the unprivileged worker UID')
    run(['docker', 'exec', container, 'unshare', '-Ur', 'true'])
    lock = validate_lock(json.loads((state / 'images.json').read_text()))
    image = lock['images']['sandbox-docker']
    image_id = run(['docker', 'image', 'inspect', image, '--format', '{{.Id}}'], capture=True)
    require(bool(re.fullmatch(r'sha256:[a-f0-9]{64}', image_id)), 'sandbox probe image identity is invalid')
    host = f'tcp://127.0.0.1:{SCOPES[scope] + 51}'
    # Image transfer reuses a verified cached artifact rather than fetching one.
    source = subprocess.Popen(['docker', 'image', 'save', image], stdout=subprocess.PIPE)
    try:
        subprocess.run(['docker', '--host', host, 'image', 'load'], stdin=source.stdout,
                       stdout=subprocess.DEVNULL, check=True)
        source.stdout.close()
        require(source.wait() == 0, 'cached sandbox probe image export failed')
    finally:
        if source.poll() is None:
            source.terminate()
            source.wait()
    nonce = secrets.token_hex(12)
    directory = '/workspace/.bind-probe-' + nonce
    marker = directory + '/marker'
    write = 'from pathlib import Path; p=Path(' + repr(marker) + '); p.parent.mkdir(mode=0o700); p.write_text(' + repr(nonce) + ')'
    try:
        run(['docker', 'exec', container, 'python3', '-c', write])
        actual = run(['docker', '--host', host, 'run', '--rm', '--pull', 'never', '--network', 'none',
                      '--entrypoint', 'sh', '--mount', f'type=bind,source={marker},target=/probe,readonly',
                      image_id, '-c', 'cat /probe'], capture=True)
        require(actual == nonce, 'Docker software bind mount did not read the sandbox workspace')
    finally:
        cleanup = 'from pathlib import Path; p=Path(' + repr(marker) + '); p.unlink(missing_ok=True); p.parent.rmdir()'
        run(['docker', 'exec', container, 'python3', '-c', cleanup])
    return {'scope': scope, 'worker_uid': 10001, 'user_namespaces': True,
            'software_bind_mount': True, 'host_socket_mounted': False,
            'probe_resources_removed': True, 'builder_container': daemon}




def configure_execution(scope: str, state: Path) -> dict:
    credentials = json.loads((state / 'credentials.json').read_text())
    require(credentials.get('scope') == scope, 'state directory belongs to another scope')
    payload = {'scope': scope, 'projects': [
        {'id': identity, 'slug': slug, 'git_proxy_token': credentials['git_proxy'][slug]}
        for slug, identity in project_map(scope).items()]}
    container = scoped_container(scope, 'deliver')
    # The short interpreter wrapper keeps code and credentials out of argv and
    # therefore out of process listings and CalledProcessError diagnostics.
    wrapper = ('import io,json,sys; data=json.load(sys.stdin); '
               'sys.stdin=io.StringIO(json.dumps(data["payload"])); '
               'sys.argv=["execution.py","configure"]; '
               'exec(compile(data["code"],"execution.py","exec"))')
    response = subprocess.run(['docker', 'exec', '-i', container, 'python3', '-c', wrapper],
                              input=json.dumps({'code': (ROOT / 'compose/execution.py').read_text(),
                                                'payload': payload}),
                              text=True, capture_output=True)
    require(response.returncode == 0, f'{scope} execution profile configuration failed')
    return {'scope': scope, **json.loads(response.stdout)}


def configure_workspaces(scope: str, state: Path, *, quiesced: bool = False) -> dict:
    """Place project worktrees on the volume shared with its Docker daemon.

    Existing worktrees may move only after the operator confirms execution is
    quiesced. Existing correct links are safe to verify during later startups.
    The database and account credentials remain on the controller-only volume.
    """
    credentials = json.loads((state / 'credentials.json').read_text())
    require(credentials.get('scope') == scope, 'state directory belongs to another scope')
    container = scoped_container(scope, 'deliver')
    script = """import os,sys,shutil
project,quiesced=sys.argv[1],sys.argv[2]=='true'
source='/data/horde/projects/'+project+'/workspaces'
target='/workspace/.horde-workspaces/'+project
os.makedirs(os.path.dirname(source),exist_ok=True)
os.makedirs(os.path.dirname(target),mode=0o700,exist_ok=True)
if os.path.islink(source):
    assert os.path.realpath(source)==target, 'Workspace link points elsewhere; reconcile manually'
elif os.path.exists(source):
    assert quiesced, 'Existing worktrees require quiesced execution before moving'
    assert not os.path.exists(target), 'Both workspace paths exist; reconcile rather than overwrite'
    shutil.move(source,target)
    os.symlink(target,source)
else:
    os.makedirs(target,mode=0o700,exist_ok=True)
    os.symlink(target,source)
"""
    for project in project_map(scope).values():
        run(['docker', 'exec', container, 'python3', '-c', script, project,
             'true' if quiesced else 'false'])
    return {'scope': scope, 'workspaces_configured': True, 'projects': project_map(scope)}


def configure_storage(scope: str, state: Path) -> dict:
    credentials = json.loads((state / 'credentials.json').read_text())
    require(credentials.get('scope') == scope, 'state directory belongs to another scope')
    policy = json.loads((state / 'config/storage-policy.json').read_text())
    container = scoped_container(scope, 'deliver')
    response = run(['docker', 'exec', container, '/usr/local/bin/horde', '--data-dir', '/data/horde',
                    'call', 'runtime_storage_configure', json.dumps(policy)], capture=True)
    return {'scope': scope, 'storage_policy_configured': True, 'result': json.loads(response)}



def configure_foundry_runtime(state: Path) -> None:
    """Configure the first Foundry component project as the real Signals service.

    Apply to an existing installation only after its Release image supports
    docker_compose.runtime_env. No runtime credential enters the OCI artifact.
    """
    credentials_path = state / 'credentials.json'
    credentials = json.loads(credentials_path.read_text())
    require(credentials.get('scope') == 'foundry', 'component runtime belongs to Foundry')
    credentials.setdefault('signals_preview', secrets.token_urlsafe(36))
    write_private(credentials_path, credentials)
    config = state / 'config'
    release = json.loads((config / 'release.json').read_text())
    for project in release['projects']:
        if project_slug('foundry', project['project_id']) != 'system':
            continue
        project['required_checks'] = [['docker', 'build', '--target', 'checks', '.']]
        target = project['docker_compose']
        # The first Signals checkpoint runs nonroot; a fresh Docker named volume
        # is root-owned, so use disposable writable container storage here.
        target['volume_name'] = None
        target['runtime_env'] = {
            'TENANT_TOKENS_JSON': 'SIGNALS_PREVIEW_TENANT_TOKENS_JSON',
            'DATABASE_PATH': 'SIGNALS_PREVIEW_DATABASE_PATH',
            'LISTEN_ADDR': 'SIGNALS_PREVIEW_LISTEN_ADDR'}
    write_private(config / 'release.json', release)
    (config / 'release.json').chmod(0o644)
    update_env(config / 'release.env', {
        'SIGNALS_PREVIEW_TENANT_TOKENS_JSON': json.dumps({'foundry': credentials['signals_preview']}),
        'SIGNALS_PREVIEW_DATABASE_PATH': '/tmp/signals.sqlite',
        'SIGNALS_PREVIEW_LISTEN_ADDR': ':8080'})


def project_ids(scope: str) -> tuple:
    return ('hello', 'calculator', 'notes') if scope == 'local' else ('system',)



def project_map(scope: str) -> dict:
    require(scope in SCOPES, 'scope must be foundry or local')
    return {slug: str(uuid.uuid5(uuid.NAMESPACE_URL,
                f'https://horde.sh/installations/{scope}/projects/{slug}'))
            for slug in project_ids(scope)}


def project_slug(scope: str, identity: str) -> str:
    for slug, canonical in project_map(scope).items():
        if identity in (slug, canonical):
            return slug
    raise ValueError('project is outside the configured installation')


def update_env(path: Path, values: dict) -> None:
    lines = [line for line in path.read_text().splitlines()
             if not any(line.startswith(key + '=') for key in values)]
    write_private(path, '\n'.join(lines) + '\n' + env_text(values))


def read_env_value(path: Path, key: str) -> str:
    values = [line.split('=', 1)[1] for line in path.read_text().splitlines()
              if line.startswith(key + '=')]
    require(len(values) == 1, f'missing or ambiguous setting {key}')
    value = values[0]
    return value[1:-1] if value.startswith("'") and value.endswith("'") else value


def configure_projects(scope: str, state: Path) -> None:
    """Use Horde's immutable UUID throughout signed module contracts."""
    identities = project_map(scope)
    credentials = json.loads((state / 'credentials.json').read_text())
    require(credentials.get('scope') == scope, 'state directory belongs to another scope')
    config = state / 'config'
    write_private(state / 'project-map.json', identities)
    for name in ('discover.env', 'discover-runs.env'):
        path = config / name
        grants = json.loads(read_env_value(path, 'ADAM_RUNS_GRANTS_JSON'))
        for grant in grants:
            grant['project_id'] = identities[project_slug(scope, grant['project_id'])]
            if grant.get('subject') == scope + '-operator':
                require(isinstance(grant.get('roles'), list), 'local operator roles must be a list')
                grant['roles'] = list(dict.fromkeys(
                    ['operator', 'approver', 'release'] + grant['roles']))
        values = {'ADAM_RUNS_GRANTS_JSON': json.dumps(grants, separators=(',', ':'))}
        if name == 'discover-runs.env':
            values['ADAM_RUNS_HORDE_PROJECT_TOKENS_JSON'] = json.dumps(
                {canonical: credentials['bridge'][slug] for slug, canonical in identities.items()},
                separators=(',', ':'))
            values['ADAM_RUNS_PROJECT_REPOSITORIES_JSON'] = json.dumps([
                {'tenant_id': scope, 'project_id': canonical, 'repo': f'/workspace/{slug}'}
                for slug, canonical in identities.items()], separators=(',', ':'))
        update_env(path, values)
    write_private(config / 'bridge.json', {'projects': [
        {'project_id': canonical, 'token_sha256': hashlib.sha256(credentials['bridge'][slug].encode()).hexdigest()}
        for slug, canonical in identities.items()]})
    (config / 'bridge.json').chmod(0o644)
    release = json.loads((config / 'release.json').read_text())
    for project in release['projects']:
        project['project_id'] = identities[project_slug(scope, project['project_id'])]
        if scope == 'foundry':
            project['required_checks'] = [['docker', 'build', '--target', 'checks', '.']]
    write_private(config / 'release.json', release)
    (config / 'release.json').chmod(0o644)


def git_policy(project: str) -> dict:
    operator = 'operator'
    release = f'release:{project}'
    worker = f'worker:{project}'
    return {'version': 1, 'groups': [], 'rules': [
        {'name': 'project-writers', 'match': {'refs': ['refs/**']},
         'effect': {'protect': {'restricts': ['create', 'update', 'delete'],
                                'bypass': [operator, release, worker]}}},
        {'name': 'main-promotion', 'match': {'refs': ['refs/heads/main']},
         'effect': {'protect': {'restricts': ['create', 'update', 'delete'],
                                'bypass': [operator, release]}}},
        {'name': 'no-force-push', 'match': {'refs': ['refs/**']},
         'effect': {'protect': {'restricts': ['force-push'], 'bypass': []}}}]}


def configure_git(scope: str, state: Path) -> None:
    """Upgrade generated Git configuration without rotating existing tokens."""
    credentials_path = state / 'credentials.json'
    credentials = json.loads(credentials_path.read_text())
    require(credentials.get('scope') == scope, 'state directory belongs to another scope')
    projects = project_ids(scope)
    credentials.setdefault('git_operator', credentials['git'])
    for kind in ('git_release', 'git_upstream', 'git_proxy'):
        values = credentials.setdefault(kind, {})
        for project in projects:
            values.setdefault(project, secrets.token_urlsafe(36))
    write_private(credentials_path, credentials)
    config = state / 'config'
    proxy = {'projects': [
        {'project_id': project, 'upstream_url': f'http://walgit:8080/{scope}/{project}.git',
         'upstream_token': credentials['git_upstream'][project],
         'token_sha256': hashlib.sha256(credentials['git_proxy'][project].encode()).hexdigest()}
        for project in projects]}
    write_private(config / 'git-proxy.json', proxy)
    (config / 'git-proxy.json').chmod(0o644)
    release_config = json.loads((config / 'release.json').read_text())
    for project in release_config['projects']:
        project['atomic_git_http'] = True
        project['git_bearer_token_env'] = 'RELEASES_WALGIT_TOKEN_' + project_slug(scope, project['project_id']).upper()
    write_private(config / 'release.json', release_config)
    (config / 'release.json').chmod(0o644)
    release_lines = [line for line in (config / 'release.env').read_text().splitlines()
                     if not line.startswith(('WALGIT_TOKEN=', 'RELEASES_WALGIT_TOKEN'))]
    additions = {'RELEASES_WALGIT_TOKEN_' + project.upper(): credentials['git_release'][project]
                 for project in projects}
    write_private(config / 'release.env', '\n'.join(release_lines) + '\n' + env_text(additions))
    store_lines = [line for line in (config / 'store.env').read_text().splitlines()
                   if not line.startswith('WALGIT_TOKEN')]
    store_values = {'WALGIT_TOKEN_OPERATOR': credentials['git_operator']}
    tokens = ['{ principal = "operator", token_env = "WALGIT_TOKEN_OPERATOR", write = true, admin = true }']
    for project in projects:
        for kind, principal in (('git_release', 'release'), ('git_upstream', 'worker')):
            name = f'WALGIT_TOKEN_{principal.upper()}_{project.upper()}'
            store_values[name] = credentials[kind][project]
            tokens.append('{ principal = "' + principal + ':' + project + '", token_env = "' + name + '", write = true, admin = false }')
        write_private(config / 'policies' / f'{project}.json', git_policy(project))
    write_private(config / 'store.env', '\n'.join(store_lines) + '\n' + env_text(store_values))
    walgit = (config / 'walgit.toml').read_text().replace('auto_create_on_push = true', 'auto_create_on_push = false')
    walgit = re.sub(r'^tokens = .*$', 'tokens = [' + ', '.join(tokens) + ']', walgit, flags=re.MULTILINE)
    write_private(config / 'walgit.toml', walgit)
    (config / 'walgit.toml').chmod(0o644)



def normalize_policy(value):
    # WALGIT serializes omitted optional fields as null and empty match lists.
    # Compare their semantic defaults while retaining unknown/nonempty fields.
    if isinstance(value, dict):
        return {key: normalize_policy(item) for key, item in value.items()
                if item is not None and not (key in ('principals', 'paths') and item == [])}
    if isinstance(value, list):
        return [normalize_policy(item) for item in value]
    return value


def register_git(scope: str, state: Path) -> dict:
    """Create allowlisted repositories and verify their saved push policies."""
    credentials = json.loads((state / 'credentials.json').read_text())
    require(credentials.get('scope') == scope, 'state directory belongs to another scope')
    token = credentials['git_operator']
    base = f'http://127.0.0.1:{SCOPES[scope] + 5}'
    result = []
    for project in project_ids(scope):
        remote = base + f'/{scope}/{project}/api'
        def request(method: str, url: str, payload=None):
            body = None if payload is None else json.dumps(payload).encode()
            message = urllib.request.Request(url, data=body, method=method,
                headers={'Authorization': 'Bearer ' + token, 'Content-Type': 'application/json'})
            try:
                with urllib.request.urlopen(message, timeout=30) as response:
                    return response.status, response.read()
            except urllib.error.HTTPError as error:
                if method == 'PUT' and url == remote and error.code == 409:
                    return error.code, b''
                raise ValueError(f'Git initialization failed for {project}: HTTP {error.code}') from None
        request('PUT', remote)
        policy = git_policy(project)
        request('PUT', remote + '/policy', policy)
        _, saved = request('GET', remote + '/policy')
        require(normalize_policy(json.loads(saved)) == normalize_policy(policy), f'Git policy verification failed for {project}')
        result.append({'project_id': project, 'registered': True, 'policy_verified': True})
    return {'scope': scope, 'projects': result}


def render(scope: str, state: Path, lock: dict, *, foundations_only: bool = False) -> dict:
    require(scope in SCOPES, 'scope must be foundry or local')
    images = validate_lock(lock, ('registry', 'sandbox-docker') if foundations_only else REQUIRED_IMAGES)['images']
    config = state.resolve() / 'config'
    for name in CONFIG_FILES:
        require((config / name).is_file(), f'missing private config {name}')
    credentials = json.loads((state / 'credentials.json').read_text())
    require(credentials.get('scope') == scope, 'state directory belongs to another scope')
    stack = json.loads((ROOT / 'compose/compose.template.json').read_text())
    if foundations_only:
        stack['services'] = {name: stack['services'][name] for name in ('registry', 'sandbox-docker', 'deploy-docker')}
        used_volumes = {mount['source'] for service in stack['services'].values()
                        for mount in service.get('volumes', []) if mount['type'] == 'volume'}
        stack['volumes'] = {name: {} for name in used_volumes}
    elif 'clickstack' not in images:
        stack['services'].pop('clickstack')
        stack['services'].pop('mongo')
        stack['volumes'].pop('mongo-data')
    base = SCOPES[scope]
    replacements = {'$ROOT': str(ROOT), '$STATE': str(state.resolve()), '$SCOPE': scope, '$BASE': str(base)}
    def expand(value):
        if isinstance(value, str):
            if value.startswith('$IMAGE:'):
                return images[value[7:]]
            for key, replacement in replacements.items():
                value = value.replace(key, replacement)
            return re.sub(r'\$PORT:(\d+)', lambda match: str(base + int(match[1])), value)
        if isinstance(value, dict):
            return {key: expand(item) for key, item in value.items()}
        if isinstance(value, list):
            return [expand(item) for item in value]
        return value
    rendered = expand(stack)
    for service in rendered['services'].values():
        files = [mount['source'] for mount in service.get('volumes', [])
                 if isinstance(mount, dict) and mount.get('type') == 'bind']
        if files:
            fingerprint = hashlib.sha256()
            for filename in sorted(files):
                path = Path(filename)
                require(path.is_file(), 'missing bind-mounted private configuration')
                fingerprint.update(path.name.encode() + b'\0' + path.read_bytes() + b'\0')
            service.setdefault('labels', {})['sh.horde.config-sha256'] = fingerprint.hexdigest()
    return rendered


def run(command: list[str], *, capture: bool = False) -> str:
    result = subprocess.run(command, check=True, text=True,
                            stdout=subprocess.PIPE if capture else None)
    return result.stdout.strip() if capture else ''


def check_disk(state: Path, minimum_gib: int = 4) -> None:
    usage = shutil.disk_usage(state)
    free = usage.free if hasattr(usage, 'free') else usage[2]
    require(free >= minimum_gib * 1024**3,
            f'disk admission held: fewer than {minimum_gib} GiB free; no caches were deleted')


def compose_command(scope: str, state: Path) -> list[str]:
    return ['docker', 'compose', '--project-name', f'hamster-{scope}',
            '--file', str(state.resolve() / 'compose.json')]



@contextmanager
def state_lease(state: Path, timeout_seconds: float = 30):
    """Serialize manifest replacement and deployment within one installation."""
    state = state.resolve()
    require(state != ROOT and ROOT not in state.parents, 'state must be outside the checkout')
    state.mkdir(parents=True, exist_ok=True, mode=0o700)
    lock_path = state / '.stack.lock'
    with lock_path.open('a') as handle:
        lock_path.chmod(0o600)
        deadline = time.monotonic() + timeout_seconds
        while True:
            try:
                fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
                break
            except BlockingIOError:
                require(time.monotonic() < deadline, 'installation lease is held by another promotion')
                time.sleep(0.05)
        try:
            yield
        finally:
            fcntl.flock(handle, fcntl.LOCK_UN)


def deploy(scope: str, state: Path, minimum_gib: int = 4, *, lease_held: bool = False) -> None:
    if not lease_held:
        with state_lease(state):
            return deploy(scope, state, minimum_gib, lease_held=True)
    lock = json.loads((state / 'images.json').read_text())
    stack = render(scope, state, lock)
    check_disk(state, minimum_gib)
    check_docker_disk(scope, minimum_gib)
    write_private(state / 'compose.json', stack)
    run(compose_command(scope, state) + ['up', '-d', '--no-build', '--pull', 'never'])


def browser_origin_resolves_loopback(scope: str) -> bool:
    require(scope in BROWSER_HOSTS, 'scope must be foundry or local')
    try:
        addresses = {ipaddress.ip_address(item[4][0]) for item in
                     socket.getaddrinfo(BROWSER_HOSTS[scope], SCOPES[scope], type=socket.SOCK_STREAM)}
    except (socket.gaierror, ValueError):
        return False
    return bool(addresses) and all(address.is_loopback for address in addresses)


def status(scope: str, state: Path) -> dict:
    containers = run(compose_command(scope, state) + ['ps', '--all', '--format', 'json'], capture=True)
    endpoints = {}
    for name, offset, path in (('discover', 0, '/'), ('discover-runs', 1, '/healthz'),
                               ('deliver-bridge', 2, '/healthz'), ('release', 3, '/healthz'),
                               ('signals', 4, '/healthz'), ('walgit', 5, '/readyz'),
                               ('clickhouse', 6, '/ping'), ('registry', 50, '/v2/')):
        try:
            with urllib.request.urlopen(f'http://127.0.0.1:{SCOPES[scope] + offset}{path}', timeout=3) as response:
                endpoints[name] = {'status': response.status, 'healthy': 200 <= response.status < 300}
        except (urllib.error.URLError, OSError):
            endpoints[name] = {'healthy': False}
    return {'scope': scope, 'endpoints': endpoints, 'containers': containers,
            'browser_origin_resolves_loopback': browser_origin_resolves_loopback(scope),
            'all_endpoints_healthy': all(item['healthy'] for item in endpoints.values()),
            'end_to_end_verified': False}


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('operation', choices=['init', 'render', 'up', 'foundations', 'register-git', 'configure-storage', 'probe-sandbox', 'configure-workspaces', 'configure-execution', 'artifact-admission', 'status', 'down'])
    parser.add_argument('--scope', choices=SCOPES, required=True)
    parser.add_argument('--state-dir', type=Path, required=True)
    parser.add_argument('--quiesced', action='store_true', help='confirm no work is executing before moving existing worktrees')
    parser.add_argument('--minimum-free-gib', type=int, default=4)
    args = parser.parse_args()
    require(args.minimum_free_gib >= 1, 'disk minimum must be positive')
    if args.operation == 'init':
        initialize(args.scope, args.state_dir)
        print(json.dumps({'scope': args.scope, 'initialized': True, 'state_dir': str(args.state_dir.resolve())}))
    elif args.operation == 'render':
        with state_lease(args.state_dir):
            lock = json.loads((args.state_dir / 'images.json').read_text())
            write_private(args.state_dir / 'compose.json', render(args.scope, args.state_dir, lock))
        print(json.dumps({'manifest': str(args.state_dir.resolve() / 'compose.json')}))
    elif args.operation == 'foundations':
        with state_lease(args.state_dir):
            lock = json.loads((args.state_dir / 'foundation-images.json').read_text())
            stack = render(args.scope, args.state_dir, lock, foundations_only=True)
            check_disk(args.state_dir, args.minimum_free_gib)
            write_private(args.state_dir / 'compose.json', stack)
            run(compose_command(args.scope, args.state_dir) + ['up', '-d', '--no-build', '--pull', 'never'])
    elif args.operation == 'up':
        deploy(args.scope, args.state_dir, args.minimum_free_gib)
    elif args.operation == 'artifact-admission':
        decision = artifact_admission(args.scope, args.state_dir)
        print(json.dumps(decision))
        require(decision['admitted'], 'scoped registry publication paused at artifact admission threshold')
    elif args.operation == 'configure-execution':
        print(json.dumps(configure_execution(args.scope, args.state_dir)))
    elif args.operation == 'configure-workspaces':
        print(json.dumps(configure_workspaces(args.scope, args.state_dir, quiesced=args.quiesced)))
    elif args.operation == 'probe-sandbox':
        print(json.dumps(probe_sandbox(args.scope, args.state_dir)))
    elif args.operation == 'configure-storage':
        print(json.dumps(configure_storage(args.scope, args.state_dir)))
    elif args.operation == 'register-git':
        print(json.dumps(register_git(args.scope, args.state_dir)))
    elif args.operation == 'status':
        print(json.dumps(status(args.scope, args.state_dir), indent=2))
    else:
        require(json.loads((args.state_dir / 'credentials.json').read_text()).get('scope') == args.scope,
                'state directory belongs to another scope')
        with state_lease(args.state_dir):
            run(compose_command(args.scope, args.state_dir) + ['down'])


if __name__ == '__main__':
    try:
        main()
    except (ValueError, OSError, subprocess.CalledProcessError) as error:
        raise SystemExit(str(error)) from None
