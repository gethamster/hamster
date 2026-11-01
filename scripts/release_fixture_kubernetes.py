"""Release-owned Kubernetes fixture credentials and interval evidence.

The caller supplies trusted kubernetes={project_id, location, cluster,
access_forward?: {namespace, service, port}} connection metadata. Reads stay in
the exact enrolled team namespace except an optional fixed Access port-forward.
"""
import base64
import datetime
import json
import importlib.util
import os
from pathlib import Path
import re
import socket
import subprocess
import sys
import tempfile
import time
import urllib.parse

import release_fixture_identity as identity
import release_fixture_transport as base
import release_preview_fixture as preview

require = base.require
TARGET = 'kubernetes-linux-x86_64'


def oci_proof(pin):
    spec = importlib.util.spec_from_file_location('release_kubernetes_images', Path(__file__).with_name('package-kubernetes-track.py'))
    producer = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(producer)
    resolver = producer.DockerImages(runner=lambda command: base.run(command, timeout=90))
    reference, manifest = resolver.resolve(pin)
    return {'root_reference': producer.canonical_image(producer.image_reference(pin)),
            'platform_reference': producer.canonical_image(reference),
            'platform_sha256': reference.rsplit('@sha256:', 1)[1],
            'config_digest': manifest['config']['digest']}


def canonical_image(reference):
    name, digest = reference.rsplit('@sha256:', 1)
    if '/' not in name:
        name = 'docker.io/library/' + name
    elif '.' not in name.split('/')[0] and ':' not in name.split('/')[0]:
        name = 'docker.io/' + name
    return name + '@sha256:' + digest


class Cluster:
    def __init__(self, context, directory):
        self.context = context
        self.tenant = context['identity']['tenant_id']
        self.namespace = 'team-' + self.tenant
        config = context.get('kubernetes') or {}
        placement = context.get('placement') or {}
        self.project = config.get('project_id', placement.get('systems_project_id'))
        self.location = config.get('location', placement.get('location'))
        self.cluster = config.get('cluster', placement.get('systems_cluster'))
        require(isinstance(self.project, str) and re.fullmatch(r'[a-z][a-z0-9-]{4,28}[a-z0-9]', self.project)
                and isinstance(self.location, str) and re.fullmatch(r'[a-z][a-z0-9-]{1,40}', self.location)
                and isinstance(self.cluster, str) and re.fullmatch(r'[a-z][a-z0-9-]{1,39}', self.cluster),
                'Trusted Kubernetes connection metadata is required')
        if placement:
            require(placement.get('kind') == 'kubernetes'
                    and placement.get('systems_project_id') == self.project
                    and placement.get('systems_cluster') == self.cluster
                    and placement.get('location') == self.location
                    and placement.get('team_namespace') == self.namespace
                    and placement.get('sandbox_namespace') == 'sandbox-' + self.tenant
                    and placement.get('openshell_workspace') == self.tenant,
                    'Kubernetes placement differs from release enrollment')
        self.connection = config
        self.image_proofs = {}
        self.env = dict(os.environ, KUBECONFIG=str(directory / 'kubeconfig'),
                        CLOUDSDK_CONTAINER_USE_APPLICATION_DEFAULT_CREDENTIALS='false')
        base.run(['gcloud', 'container', 'clusters', 'get-credentials', self.cluster,
                  '--project=' + self.project, '--location=' + self.location,
                  '--dns-endpoint', '--quiet'], env=self.env)
        self.prefix = ['kubectl', '--context=gke_' + self.project + '_' + self.location + '_' + self.cluster,
                       '--request-timeout=30s']
        self.verify_namespace()

    def get(self, kind, name=None):
        require(kind in ('namespace', 'pods', 'pod', 'secret', 'configmap', 'events'),
                'Unsupported release evidence resource')
        if name is not None:
            require(re.fullmatch(r'[a-z][a-z0-9.-]{0,62}', name), 'Invalid namespace resource name')
        command = self.prefix + ['--namespace=' + self.namespace, 'get', kind]
        if name:
            command.append(name)
        return json.loads(base.run(command + ['-o=json'], env=self.env))

    def verify_namespace(self):
        namespace = self.get('namespace', self.namespace)
        metadata = namespace.get('metadata', {})
        labels = metadata.get('labels', {})
        expected = self.context['identity']
        require(metadata.get('name') == self.namespace and not metadata.get('deletionTimestamp')
                and metadata.get('uid') == expected['installation_id'] == expected['instance_id']
                and labels.get('platform.tryhamster.dev/tenant') == self.tenant
                and labels.get('app.kubernetes.io/managed-by') == 'oss-tenant-manager',
                'Kubernetes namespace is not the enrolled release installation')

    def object(self, kind, name):
        value = self.get(kind, name)
        metadata = value.get('metadata', {})
        require(metadata.get('namespace') == self.namespace and metadata.get('name') == name
                and not metadata.get('deletionTimestamp'), 'Release resource moved or is deleting')
        return value

    def verify_release(self):
        self.verify_namespace()
        snapshot = json.loads(self.object('configmap', 'system-release')['data']['snapshot.json'])
        require(snapshot.get('track') == self.context['stage']
                and snapshot.get('manifest_digest') == self.context['digest']
                and isinstance(snapshot.get('artifact_digests'), dict)
                and snapshot['artifact_digests'], 'Installed Kubernetes release differs from candidate')
        selected = self.context['entry']
        names = selected['targets'][TARGET]['components']
        require(set(names) == set(snapshot['artifact_digests']), 'Snapshot component set differs from signed entry')
        expected_pins = {name: selected['components'][name]['artifacts'][TARGET] for name in names}
        for name, pin in expected_pins.items():
            require(pin['sha256'] == snapshot['artifact_digests'][name], 'Snapshot digest differs from signed artifact')
            cache_key = (pin['uri'], pin['sha256'], pin['bytes'])
            if cache_key not in self.image_proofs:
                self.image_proofs[cache_key] = oci_proof(pin)
        pods = self.get('pods').get('items', [])
        require(0 < len(pods) <= 32, 'Unexpected release tenant pod population')
        live, seen = [], set()
        components = {'native-agent': 'agent', 'studio': 'studio', 'studio-proxy': 'nginx',
                      'postgres': 'postgres', 'identity': 'zitadel'}
        for pod in pods:
            meta = pod.get('metadata', {})
            require(meta.get('namespace') == self.namespace and meta.get('uid'), 'Invalid tenant pod identity')
            if pod.get('status', {}).get('phase') == 'Succeeded':
                continue
            require(not meta.get('deletionTimestamp') and pod.get('status', {}).get('phase') == 'Running',
                    'Tenant pod is not running')
            statuses = pod.get('status', {}).get('containerStatuses', [])
            require(statuses and all(row.get('ready') and isinstance(row.get('state', {}).get('running'), dict)
                                     for row in statuses), 'Tenant container is not ready')
            for row in statuses:
                component = components.get(row['name'])
                expected = snapshot['artifact_digests'].get(component)
                pin = expected_pins.get(component)
                proof = self.image_proofs[(pin['uri'], pin['sha256'], pin['bytes'])] if pin else {}
                declared = next((container.get('image', '') for container in pod.get('spec', {}).get('containers', [])
                                 if container.get('name') == row['name']), '')
                require(expected and re.fullmatch(r'[0-9a-f]{64}', expected)
                        and '@sha256:' in declared and canonical_image(declared) == proof.get('root_reference')
                        and any(str(row.get('imageID', '')).endswith('sha256:' + digest)
                                for digest in (expected, proof['platform_sha256'])),
                        'Running container differs from signed release artifact')
                seen.add(component)
            live.append(pod)
        require(any(pod['metadata']['name'] == 'native-agent-0' for pod in live), 'Release Agent pod is absent')
        require(seen == set(snapshot['artifact_digests']), 'Incomplete Kubernetes artifact coverage')
        return snapshot, live

    def token(self):
        before, _ = self.verify_release()
        secret = self.object('secret', 'runtime-identity')['data']
        config = json.loads(base64.b64decode(secret['runtime.json'], validate=True))
        require(config.get('issuer') == self.context['identity']['public_url'].rstrip('/'),
                'Tenant runtime issuer differs from the public origin')
        allowed = {'/run/system-identity/runtime.secret': 'runtime.secret',
                   '/run/system-identity/api.secret': 'api.secret'}
        def read(path):
            require(path in allowed and allowed[path] in secret, 'Runtime credential escaped tenant identity')
            return base64.b64decode(secret[allowed[path]], validate=True)
        result = identity.mint(config, read, lambda: int(time.time()))
        native = self.object('secret', 'native-env')['data']
        values = {key: base64.b64decode(value, validate=True).decode() for key, value in native.items()}
        require(values.get('SYSTEM_AGENT_SERVICE_SUBJECT') == config['subject'], 'Runtime principal changed')
        pod = self.object('pod', 'native-agent-0')
        containers = pod['spec']['containers']
        agent = next(row for row in containers if row['name'] == 'native-agent')
        values.update({item['name']: item['value'] for item in agent.get('env', []) if 'value' in item})
        require(values.get('SYSTEM_AGENT_SANDBOX_BACKEND') == 'openshell', 'Agent is not using OpenShell')
        fields = {'endpoint': 'SYSTEM_AGENT_OPENSHELL_ENDPOINT', 'workspace': 'SYSTEM_AGENT_OPENSHELL_WORKSPACE',
                  'workload_template': 'SYSTEM_AGENT_OPENSHELL_WORKLOAD_TEMPLATE',
                  'workload_template_version': 'SYSTEM_AGENT_OPENSHELL_WORKLOAD_TEMPLATE_VERSION',
                  'sandbox_image': 'SYSTEM_AGENT_OPENSHELL_IMAGE'}
        access = {key: values[name] for key, name in fields.items()}
        configured = self.context.get('fixture') or {}
        ca = configured.get('ca_pem')
        if ca is None and configured.get('ca_file'):
            path = Path(configured['ca_file'])
            require(path.is_file() and not path.is_symlink() and path.stat().st_size <= 1024 * 1024,
                    'Invalid operator-provided Access CA')
            ca = path.read_text()
        for key in fields:
            require(key not in configured or configured[key] == access[key], 'Access enrollment differs from operator scope')
        result['access'] = {**access, 'ca_pem': ca}
        base.access_metadata(result, self.context)
        after, _ = self.verify_release()
        require(after == before, 'Kubernetes release changed during credential acquisition')
        return result

    def forward(self, endpoint):
        route = self.connection.get('access_forward')
        if not route:
            return None, None
        require(set(route) == {'namespace', 'service', 'port'}
                and route['namespace'] == 'platform-access' and route['service'] == 'sandbox-access'
                and type(route['port']) is int and 0 < route['port'] <= 65535,
                'Access forwarding must name the trusted platform service')
        service = json.loads(base.run(self.prefix + ['--namespace=platform-access', 'get', 'service',
            'sandbox-access', '-o=json'], env=self.env))
        require(service.get('metadata', {}).get('namespace') == 'platform-access'
                and service.get('metadata', {}).get('name') == 'sandbox-access'
                and any(port.get('port') == route['port'] for port in service.get('spec', {}).get('ports', [])),
                'Access service does not expose the configured TLS port')
        with socket.socket() as reserve:
            reserve.bind(('127.0.0.1', 0))
            port = reserve.getsockname()[1]
        forward_prefix = [value for value in self.prefix if not value.startswith('--request-timeout=')]
        process = subprocess.Popen(forward_prefix + ['--request-timeout=0', '--namespace=' + route['namespace'], 'port-forward',
            '--address=127.0.0.1', 'service/' + route['service'], f'{port}:{route["port"]}'],
            env=self.env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
        try:
            deadline = time.monotonic() + 30
            while time.monotonic() < deadline:
                require(process.poll() is None, 'Access port-forward stopped')
                try:
                    with socket.create_connection(('127.0.0.1', port), timeout=.2):
                        return process, '127.0.0.1:' + str(port)
                except OSError:
                    time.sleep(.2)
            raise RuntimeError('Access port-forward did not become ready')
        except Exception:
            base.stop(process)
            raise


def pod_state(pods):
    return [{'name': pod['metadata']['name'], 'uid': pod['metadata']['uid'],
             'containers': [{'name': row['name'], 'restart_count': row.get('restartCount', 0),
                             'image_id': row.get('imageID'), 'last_state': row.get('lastState', {})}
                            for row in pod.get('status', {}).get('containerStatuses', [])]}
            for pod in pods]


def prepare(context, directory, expires):
    base.scope(context, expires, None)
    directory = Path(directory).resolve()
    require(directory.is_dir() and directory.stat().st_uid == os.geteuid()
            and directory.stat().st_mode & 0o077 == 0, 'Private evidence directory required')
    state = directory / (context['identity']['tenant_id'] + '-' + context['stage'] + '-preview-state.json')
    process = tunnel = None
    with tempfile.TemporaryDirectory(prefix='release-kubernetes-', dir=directory) as path:
        temporary = Path(path)
        cluster = Cluster(context, temporary)
        try:
            token = cluster.token()
            access = base.access_metadata(token, context)
            config = base.fixture_config(context, access, temporary, expires)
            preview.configuration(config, time.time())
            (temporary / 'access.pem').write_text(access['ca_pem'])
            (temporary / 'access.pem').chmod(0o600)
            preview.save(temporary / 'bearer.json', {key: token[key] for key in ('access_token', 'expires_at')})
            tunnel, address = cluster.forward(access['endpoint'])
            if address:
                config['connect_address'] = address
            preview.save(temporary / 'fixture.json', config)
            process = subprocess.Popen([sys.executable, str(Path(__file__).with_name('release_preview_fixture.py')),
                str(temporary / 'fixture.json'), str(state)], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                start_new_session=True)
            deadline = min(expires, time.time() + 1500)
            while process.poll() is None:
                require(time.time() < deadline and (tunnel is None or tunnel.poll() is None), 'Fixture connection expired')
                try:
                    process.wait(timeout=max(1, min(120, token['expires_at'] - time.time() - 30, deadline - time.time())))
                except subprocess.TimeoutExpired:
                    token = cluster.token()
                    require(base.access_metadata(token, context) == access, 'Access enrollment changed')
                    preview.save(temporary / 'bearer.json', {key: token[key] for key in ('access_token', 'expires_at')})
            require(process.returncode == 0, 'Authorized Kubernetes fixture creation failed')
            result = json.loads(process.stdout.read(65537))
            durable = preview.private_json(state)
            require(durable.get('phase') == 'ready' and result
                    and all(durable.get(key) == value for key, value in result.items()), 'Unverified fixture receipt')
            _, pods = cluster.verify_release()
            preview.save(directory / (cluster.tenant + '-kubernetes-baseline.json'),
                {'tenant_id': cluster.tenant, 'installation_id': context['identity']['installation_id'],
                 'manifest_digest': context['digest'], 'started_at': int(time.time()), 'pods': pod_state(pods),
                 'image_proofs': list(cluster.image_proofs.values())})
            return result
        finally:
            try:
                base.stop(process)
            finally:
                base.stop(tunnel)


def timestamp(value):
    return datetime.datetime.fromisoformat(value.replace('Z', '+00:00')).timestamp()


def unexpected(message):
    try:
        value = json.loads(message)
    except ValueError:
        return bool(re.search(r'^(?:[\dTZ:.+-]+\s+)?(?:error|fatal|panic|traceback)\b|^thread .+ panicked at', message, re.I))
    if not isinstance(value, dict):
        return False
    level = str(value.get('level', value.get('severity', ''))).lower()
    status = value.get('status_code', value.get('status'))
    return (level in ('error', 'fatal', 'critical', 'panic', 'emergency', 'alert')
            or value.get('error') not in (None, False, '')
            or type(status) is int and 500 <= status <= 599)


def cloud_logs(cluster, started_at, ended_at):
    instant = lambda value: datetime.datetime.fromtimestamp(value, datetime.timezone.utc).isoformat().replace('+00:00', 'Z')
    labels = {'project_id': cluster.project, 'location': cluster.location,
              'cluster_name': cluster.cluster, 'namespace_name': cluster.namespace}
    query = ' AND '.join(['resource.type="k8s_container"',
        *['resource.labels.' + key + '=' + json.dumps(value) for key, value in labels.items()],
        'timestamp>=' + json.dumps(instant(started_at)), 'timestamp<=' + json.dumps(instant(ended_at)),
        'severity>=ERROR'])
    errors, entries, raw = [], [], ''
    with tempfile.TemporaryFile() as output:
        try:
            completed = subprocess.run(['gcloud', 'logging', 'read', query, '--project=' + cluster.project,
                '--format=json', '--limit=201'], stdout=output, stderr=subprocess.DEVNULL,
                timeout=90, env=cluster.env, check=False)
            if completed.returncode:
                errors.append({'error': 'cloud_log_collection_failed'})
        except (subprocess.SubprocessError, OSError):
            errors.append({'error': 'cloud_log_collection_failed'})
        output.seek(0, 2)
        size = output.tell()
        output.seek(0)
        raw = output.read(4 * 1024 * 1024).decode(errors='replace')
    if size > 4 * 1024 * 1024:
        errors.append({'error': 'cloud_log_evidence_truncated', 'bytes': size})
    else:
        try:
            entries = json.loads(raw)
            require(isinstance(entries, list), 'Cloud logs must be a list')
            if len(entries) >= 201:
                errors.append({'error': 'cloud_log_evidence_truncated', 'rows': len(entries)})
            for entry in entries:
                resource = entry.get('resource', {})
                require(resource.get('type') == 'k8s_container'
                        and all(resource.get('labels', {}).get(key) == value for key, value in labels.items())
                        and started_at <= timestamp(entry['timestamp']) <= ended_at
                        and entry.get('severity') in ('ERROR', 'CRITICAL', 'ALERT', 'EMERGENCY'),
                        'Cloud log escaped the candidate interval or namespace')
        except (ValueError, KeyError, TypeError, AttributeError):
            errors.append({'error': 'invalid_cloud_log_evidence'})
            if not isinstance(entries, list):
                entries = []
    return {'query': query, 'entries': entries, 'raw': raw, 'errors': errors}


def collect(context, started_at, ended_at, directory):
    require(0 < started_at <= ended_at <= time.time() + 5, 'Invalid release evidence interval')
    base.scope(context, int(time.time()) + 60, None)
    directory = Path(directory).resolve()
    baseline = preview.private_json(directory / (context['identity']['tenant_id'] + '-kubernetes-baseline.json'))
    require(baseline['installation_id'] == context['identity']['installation_id']
            and baseline['manifest_digest'] == context['digest'] and baseline['started_at'] <= started_at,
            'Missing candidate-bound observation baseline')
    with tempfile.TemporaryDirectory(prefix='release-evidence-', dir=directory) as path:
        cluster = Cluster(context, Path(path))
        verification_error = None
        try:
            _, pods = cluster.verify_release()
        except ValueError as error:
            cluster.verify_namespace()
            pods = cluster.get('pods').get('items', [])
            require(len(pods) <= 32 and all(pod.get('metadata', {}).get('namespace') == cluster.namespace for pod in pods),
                    'Unexpected namespace pod population')
            verification_error = str(error)
        current = pod_state(pods)
        before = {(pod['name'], row['name']): (pod['uid'], row['restart_count'])
                  for pod in baseline['pods'] for row in pod['containers']}
        after = {(pod['name'], row['name']): (pod['uid'], row['restart_count'])
                 for pod in current for row in pod['containers']}
        restarts = [{'pod': key[0], 'container': key[1], 'before': before.get(key), 'after': after.get(key)}
                    for key in sorted(set(before) | set(after)) if before.get(key) != after.get(key)]
        logs = [{'verification_error': verification_error}] if verification_error else []
        raw = []
        since = datetime.datetime.fromtimestamp(started_at, datetime.timezone.utc).isoformat().replace('+00:00', 'Z')
        for pod in current:
            for row in pod['containers']:
                command = cluster.prefix + ['--namespace=' + cluster.namespace, 'logs', pod['name'],
                    '--container=' + row['name'], '--since-time=' + since, '--timestamps=true', '--limit-bytes=1000000']
                try:
                    content = base.run(command, env=cluster.env).decode()
                except (RuntimeError, UnicodeError):
                    logs.append({'pod': pod['name'], 'container': row['name'], 'error': 'log_collection_failed'})
                    continue
                raw.append({'pod': pod['name'], 'container': row['name'], 'content': content})
                if len(content.encode()) >= 1000000:
                    logs.append({'pod': pod['name'], 'container': row['name'], 'error': 'log_evidence_truncated'})
                for line in content.splitlines():
                    instant, separator, message = line.partition(' ')
                    if not separator:
                        logs.append({'pod': pod['name'], 'container': row['name'], 'error': 'log_timestamp_missing'})
                        continue
                    try:
                        observed = timestamp(instant)
                    except ValueError:
                        logs.append({'pod': pod['name'], 'container': row['name'], 'error': 'invalid_log_timestamp'})
                        continue
                    if started_at <= observed <= ended_at and unexpected(message):
                        logs.append({'pod': pod['name'], 'container': row['name'], 'line': line})
        events = cluster.get('events').get('items', [])
        for event in events:
            instant = event.get('eventTime') or event.get('lastTimestamp') or event.get('metadata', {}).get('creationTimestamp')
            if event.get('type') == 'Warning' and instant and started_at <= timestamp(instant) <= ended_at:
                logs.append({'event': event})
        cloud = cloud_logs(cluster, started_at, ended_at)
        logs.extend({'cloud_log': entry} for entry in cloud['entries'])
        logs.extend(cloud['errors'])
        cluster.verify_namespace()
        return {'tenant_id': cluster.tenant, 'namespace': cluster.namespace,
                'installation_id': context['identity']['installation_id'], 'manifest_digest': context['digest'],
                'started_at': started_at, 'ended_at': ended_at, 'logs': logs, 'restarts': restarts,
                'raw_logs': raw, 'pods': current, 'events': events, 'cloud_logs': cloud,
                'image_proofs': list(cluster.image_proofs.values())}
