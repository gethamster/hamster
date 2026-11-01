"""Private IAP transport for one already enrolled release-test tenant.

prepare(context, directory, expires, *, native_release_id, ssh_key_file=None)
returns the real preview fixture. Only fixture identity state remains locally.
"""
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import signal
import socket
import subprocess
import sys
import tempfile
import time
import urllib.parse
import uuid

import release_preview_fixture as preview


def require(value, message):
    if not value:
        raise ValueError(message)


def scope(context, expires, native_release_id):
    identity = context['identity']
    release = context['release_id']
    require(re.fullmatch(r'[a-f0-9]{64}', release)
            and re.fullmatch(r'[a-f0-9]{64}', context['digest']), 'Invalid release digest')
    role = identity['tenant_id'].removeprefix('rt-' + release[:12] + '-')
    require(identity['tenant_id'] == 'rt-' + release[:12] + '-' + role
            and role in ('p', 'e1', 'e2')
            and (context['stage'] == ('developer-preview' if role == 'p' else 'early-release')
                 or role == 'p' and context['stage'] == 'general-release'
                 and context.get('purpose') == 'baseline_repair'),
            'Only an enrolled release-owned tenant can receive a fixture')
    expected = str(uuid.UUID(bytes=hashlib.sha256(
        f"{release}:{context['workflow_run_id']}:{identity['tenant_id']}:provision".encode()).digest()[:16]))
    kubernetes = identity.get('target') == 'kubernetes-linux-x86_64'
    require(identity['operation_id'] == expected and (
                identity['instance_id'] == identity['installation_id'] if kubernetes
                else re.fullmatch(r'[0-9]+', identity['instance_id'])),
            'Release tenant operation or VM identity differs')
    require(str(uuid.UUID(identity['installation_id'])) == identity['installation_id'], 'Invalid installation identity')
    require(re.fullmatch(r'[a-z][a-z0-9-]{4,28}[a-z0-9]', context['project_id']), 'Invalid tenant GCP project')
    require(kubernetes and native_release_id is None or isinstance(native_release_id, str)
            and re.fullmatch(r'[A-Za-z0-9._-]{1,128}', native_release_id), 'Invalid native release identity')
    require(type(expires) is int and time.time() < expires <= time.time() + 7200, 'Expired release fixture ownership')
    seed = context['seed']
    for key in ('actor_id', 'organization_id', 'conversation_id'):
        require(str(uuid.UUID(seed[key])) == seed[key] and uuid.UUID(seed[key]).int, 'Invalid browser seed identity')
    project = seed.get('org_project_id', seed.get('project_id'))
    require(isinstance(project, str) and re.fullmatch(r'[A-Za-z0-9._:/-]{1,128}', project),
            'Browser conversation has no valid execution project')
    expected = dict(schema_version=1, tenant_id=identity['tenant_id'], instance_id=identity['instance_id'],
                installation_id=identity['installation_id'], stage=context['stage'],
                manifest_digest=context['digest'], release_id=native_release_id)
    if context['stage'] == 'general-release':
        expected['purpose'] = 'baseline_repair'
    return expected


def run(command, timeout=180, env=None):
    try:
        result = subprocess.run(command, check=True, stdout=subprocess.PIPE,
                                stderr=subprocess.DEVNULL, timeout=timeout, env=env)
    except (subprocess.SubprocessError, OSError) as error:
        raise RuntimeError('Release-owned guest transport command failed') from error
    require(len(result.stdout) <= 1024 * 1024, 'Oversized guest transport response')
    return result.stdout


def resolve_instance(context):
    expected = context['identity']
    values = json.loads(run(['gcloud', 'compute', 'instances', 'list',
        '--project=' + context['project_id'], '--filter=id=' + expected['instance_id'],
        '--limit=2', '--format=json']))
    require(isinstance(values, list) and len(values) == 1, 'Expected one enrolled GCE instance')
    instance = values[0]
    require(str(instance.get('id')) == expected['instance_id'] and instance.get('status') == 'RUNNING'
            and instance.get('labels', {}).get('tenant-id') == expected['tenant_id']
            and instance.get('labels', {}).get('managed-by') == 'oss-platform',
            'Resolved VM is not the enrolled release-test tenant')
    name, zone = instance.get('name', ''), instance.get('zone', '').rsplit('/', 1)[-1]
    require(re.fullmatch(r'[a-z][a-z0-9-]{0,62}', name)
            and re.fullmatch(r'[a-z]+-[a-z0-9]+[0-9]-[a-z]', zone), 'Invalid GCE instance location')
    return name, zone


class Guest:
    def __init__(self, context, directory, ssh_key_file):
        self.context = context
        self.name, self.zone = resolve_instance(context)
        self.key = str(Path(ssh_key_file).absolute()) if ssh_key_file else str(directory / 'operator-ssh')
        if ssh_key_file:
            key = Path(self.key)
            require(key.is_file() and not key.is_symlink() and key.stat().st_mode & 0o077 == 0,
                    'Operator SSH key must be an existing private regular file')
        self.flags = ['--project=' + context['project_id'], '--zone=' + self.zone,
                      '--tunnel-through-iap', '--quiet', '--ssh-key-file=' + self.key]
        if not ssh_key_file:
            self.flags.append('--ssh-key-expire-after=2h')
        suffix = context['release_id'][:20] + '-' + uuid.uuid4().hex[:12]
        self.root = '/tmp/release-' + suffix + '-owned'
        self.upload = '/tmp/release-' + suffix + '-upload'
        self.owner = suffix

    def ssh(self, command, timeout=180):
        return run(['gcloud', 'compute', 'ssh', self.name, *self.flags,
                    '--command=' + command, '--ssh-flag=-oBatchMode=yes'], timeout)

    def install(self, expected, directory):
        source = Path(__file__).with_name('release_fixture_identity.py')
        require(source.is_file() and not source.is_symlink(), 'Reviewed guest identity helper is missing')
        digest = hashlib.sha256(source.read_bytes()).hexdigest()
        gate = directory / 'expected.json'
        preview.save(gate, expected)
        self.ssh('set -e; umask 077; mkdir -m 700 -- ' + self.upload
                 + '; printf %s ' + self.owner + ' > ' + self.upload + '/.owner; sudo -n sh -c '
                 + shlex.quote('umask 077; mkdir -m 700 -- ' + self.root
                               + ' && printf %s ' + self.owner + ' > ' + self.root + '/.owner'))
        run(['gcloud', 'compute', 'scp', str(source), str(gate),
             self.name + ':' + self.upload + '/', *self.flags])
        self.ssh('sudo -n install -m 600 -o root -g root -- '
                 + self.upload + '/release_fixture_identity.py ' + self.root + '/identity.py'
                 + ' && sudo -n install -m 600 -o root -g root -- '
                 + self.upload + '/expected.json ' + self.root + '/expected.json'
                 + ' && sudo -n sh -c ' + shlex.quote(
                     'printf %s ' + shlex.quote(digest + '  ' + self.root + '/identity.py\n')
                     + ' | sha256sum --check --status'))

    def token(self):
        result = json.loads(self.ssh('sudo -n python3 ' + self.root + '/identity.py '
                                    + self.root + '/expected.json', 90))
        require(set(result) in ({'access_token', 'expires_at'}, {'access_token', 'expires_at', 'access'})
                and type(result['expires_at']) is int
                and time.time() + 10 < result['expires_at'] <= time.time() + 300,
                'Guest identity helper did not return a fresh bounded token')
        return result

    def tunnel(self, endpoint):
        url = urllib.parse.urlsplit(endpoint)
        require(url.scheme == 'https' and url.hostname and not url.username and not url.password,
                'Invalid Access endpoint')
        host = url.hostname
        require(re.fullmatch(r'[A-Za-z0-9.-]+', host), 'Unsupported Access tunnel hostname')
        with socket.socket() as reserve:
            reserve.bind(('127.0.0.1', 0))
            port = reserve.getsockname()[1]
        command = ['gcloud', 'compute', 'ssh', self.name, *self.flags, '--', '-N',
                   '-oBatchMode=yes', '-oExitOnForwardFailure=yes', '-oServerAliveInterval=15',
                   '-oServerAliveCountMax=3', '-L', f'127.0.0.1:{port}:{host}:{url.port or 443}']
        process = subprocess.Popen(command, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                   start_new_session=True)
        try:
            deadline = time.monotonic() + 30
            while time.monotonic() < deadline:
                require(process.poll() is None, 'Release guest SSH tunnel exited')
                try:
                    with socket.create_connection(('127.0.0.1', port), timeout=.2):
                        return process, f'127.0.0.1:{port}'
                except OSError:
                    time.sleep(.2)
            raise RuntimeError('Release guest SSH tunnel did not become ready')
        except Exception:
            stop(process)
            raise

    def cleanup(self):
        root_cleanup = ('set -e; if test -d ' + self.root + '; then test "$(cat '
                        + self.root + '/.owner)" = ' + self.owner + '; rm -f -- '
                        + self.root + '/identity.py ' + self.root + '/expected.json '
                        + self.root + '/.owner; rmdir -- ' + self.root + '; fi')
        upload_cleanup = ('set -e; if test -d ' + self.upload + '; then test "$(cat '
                          + self.upload + '/.owner)" = ' + self.owner + '; rm -f -- '
                          + self.upload + '/release_fixture_identity.py ' + self.upload + '/expected.json '
                          + self.upload + '/.owner; rmdir -- ' + self.upload + '; fi')
        self.ssh('status=0; sh -c ' + shlex.quote(upload_cleanup) + ' || status=1; '
                 + 'sudo -n sh -c ' + shlex.quote(root_cleanup) + ' || status=1; exit "$status"')


def stop(process):
    if process is not None:
        try:
            os.killpg(process.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        try:
            process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            os.killpg(process.pid, signal.SIGKILL)
            process.wait(timeout=5)


def access_metadata(token, context):
    value = token.get('access') or context.get('fixture')
    require(isinstance(value, dict), 'Installed Access enrollment metadata is unavailable')
    fields = ('endpoint', 'workspace', 'workload_template', 'workload_template_version', 'sandbox_image')
    require(all(key in value for key in fields), 'Incomplete trusted Access metadata')
    ca = value.get('ca_pem')
    if ca is None and value.get('ca_file'):
        path = Path(value['ca_file'])
        require(path.is_file() and not path.is_symlink() and path.stat().st_size <= 1024 * 1024,
                'Invalid trusted Access certificate path')
        ca = path.read_text()
    require(isinstance(ca, str) and len(ca) <= 1024 * 1024
            and '-----BEGIN CERTIFICATE-----' in ca and 'PRIVATE KEY' not in ca,
            'Missing trusted Access certificate')
    return {**{key: value[key] for key in fields}, 'ca_pem': ca}


def fixture_config(context, access, temporary, expires):
    seed = context['seed']
    value = dict(schema_version=1, release_id=context['release_id'], manifest_digest=context['digest'],
                workflow_run_id=str(context['workflow_run_id']), stage=context['stage'],
                tenant_id=context['identity']['tenant_id'], expires_at=expires,
                actor_id=seed['actor_id'], organization_id=seed['organization_id'],
                conversation_id=seed['conversation_id'], project_id=seed.get('org_project_id', seed.get('project_id')),
                **{key: access[key] for key in ('endpoint', 'workspace', 'workload_template',
                                                'workload_template_version', 'sandbox_image')},
                ca_file=str(temporary / 'access.pem'), bearer_file=str(temporary / 'bearer.json'))
    if context['stage'] == 'general-release':
        value['purpose'] = 'baseline_repair'
    return value


def prepare(context, directory, expires, *, native_release_id, ssh_key_file=None):
    if context['identity'].get('target') == 'kubernetes-linux-x86_64':
        import release_fixture_kubernetes
        return release_fixture_kubernetes.prepare(context, directory, expires)
    expected = scope(context, expires, native_release_id)
    directory = Path(directory).resolve()
    require(directory.is_dir() and directory.stat().st_uid == os.geteuid()
            and directory.stat().st_mode & 0o077 == 0, 'Fixture directory must be owner-only')
    state = directory / (expected['tenant_id'] + '-' + context['stage'] + '-preview-state.json')
    with tempfile.TemporaryDirectory(prefix=expected['tenant_id'] + '-', dir=directory) as path:
        temporary = Path(path)
        guest = Guest(context, temporary, ssh_key_file)
        tunnel = process = None
        attempted = False
        try:
            attempted = True
            guest.install(expected, temporary)
            token = guest.token()
            access = access_metadata(token, context)
            config = fixture_config(context, access, temporary, expires)
            preview.configuration(config, time.time())
            (temporary / 'access.pem').write_text(access['ca_pem'])
            (temporary / 'access.pem').chmod(0o600)
            preview.save(temporary / 'bearer.json', {key: token[key] for key in ('access_token', 'expires_at')})
            tunnel, address = guest.tunnel(config['endpoint'])
            config['connect_address'] = address
            config_path = temporary / 'fixture.json'
            preview.save(config_path, config)
            process = subprocess.Popen([sys.executable, str(Path(__file__).with_name('release_preview_fixture.py')),
                                        str(config_path), str(state)], stdout=subprocess.PIPE,
                                       stderr=subprocess.DEVNULL, start_new_session=True)
            deadline = min(expires, time.time() + 1500)
            while process.poll() is None:
                require(time.time() < deadline and tunnel.poll() is None, 'Release fixture transport expired')
                try:
                    refresh = max(1, min(120, token['expires_at'] - time.time() - 30))
                    process.wait(timeout=min(refresh, max(1, deadline - time.time())))
                except subprocess.TimeoutExpired:
                    token = guest.token()
                    require(access_metadata(token, context) == access, 'Access enrollment changed during fixture creation')
                    preview.save(temporary / 'bearer.json', {key: token[key] for key in ('access_token', 'expires_at')})
            require(process.returncode == 0, 'Authorized release fixture creation failed')
            output = process.stdout.read(65537)
            require(len(output) <= 65536, 'Oversized fixture result')
            result = json.loads(output)
            durable = preview.private_json(state)
            require(durable.get('phase') == 'ready'
                    and all(durable.get(key) == value for key, value in result.items())
                    and result.get('conversation_id') == context['seed']['conversation_id'],
                    'Fixture result differs from its durable identity')
            return result
        finally:
            failures = []
            for cleanup in (lambda: stop(process), lambda: stop(tunnel),
                            lambda: guest.cleanup() if attempted else None):
                try:
                    cleanup()
                except Exception as error:
                    failures.append(error)
            if failures:
                raise RuntimeError('Release fixture transport cleanup was not verified') from failures[0]


def collect(context, started_at, ended_at, directory):
    require(context['identity'].get('target') == 'kubernetes-linux-x86_64',
            'Namespace collection requires the Kubernetes production profile')
    import release_fixture_kubernetes
    return release_fixture_kubernetes.collect(context, started_at, ended_at, directory)
