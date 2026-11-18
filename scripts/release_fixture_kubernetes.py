"""Release-owned Kubernetes fixture credentials and interval evidence.

The caller supplies trusted kubernetes={project_id, location, cluster,
access_forward?: {namespace, service, port}} connection metadata. Reads stay in
the exact enrolled team namespace and explicitly owned dependency cohort.
Access forwarding remains restricted to the shared or exact cohort service.
"""
import base64
import datetime
import hashlib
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


def dependency_proof(reference):
    """Resolve an operator's immutable dependency through the existing OCI verifier."""
    require(isinstance(reference, str) and re.fullmatch(
        r'(?:[a-z0-9-]+-docker\.pkg\.dev|ghcr\.io|docker\.io)/[A-Za-z0-9._/-]+@sha256:[a-f0-9]{64}', reference)
        and all(part not in ('', '.', '..') for part in reference.split('/')), 'Invalid dependency image pin')
    digest = reference.rsplit(':', 1)[1]
    raw = base.run(['docker', 'buildx', 'imagetools', 'inspect', reference, '--raw'], timeout=90)
    require(len(raw) <= 4 * 1024 * 1024, 'Dependency manifest is too large')
    if hashlib.sha256(raw).hexdigest() != digest and raw.endswith(b'\n'):
        raw = raw[:-1]
    require(hashlib.sha256(raw).hexdigest() == digest, 'Dependency manifest differs from its pin')
    return oci_proof({'uri': 'oci://' + reference, 'sha256': digest, 'bytes': len(raw)})


def cohort_namespaces(descriptor):
    short = descriptor['release_id'][:12]
    expected = {'systems': 'release-' + short + '-services', 'sandboxes': 'release-' + short + '-gateway'}
    rows = [row for row in descriptor['resources'] if row['kind'] == 'Namespace']
    require(len(rows) == 2 and {row['cluster']: row['name'] for row in rows} == expected
            and all(row['namespace'] is None and isinstance(row['uid'], str)
                    and re.fullmatch(r'[a-f0-9-]{36}', row['uid']) for row in rows),
            'Cohort telemetry requires its exact two owned namespaces')
    return sorted(rows, key=lambda row: row['cluster'])


def verify_cohort_namespace(metadata, descriptor, row):
    labels, annotations = metadata.get('labels', {}), metadata.get('annotations', {})
    require(metadata.get('name') == row['name'] and metadata.get('uid') == row['uid']
            and not metadata.get('deletionTimestamp')
            and labels.get('app.kubernetes.io/managed-by') == 'oss-release-cohort'
            and labels.get('platform.tryhamster.dev/release-cohort') == descriptor['release_id'][:12]
            and annotations.get('platform.tryhamster.dev/release-id') == descriptor['release_id']
            and annotations.get('platform.tryhamster.dev/workflow-run') == str(descriptor['workflow_run_id'])
            and annotations.get('platform.tryhamster.dev/expires-at') == str(descriptor['expires_at']),
            'Cohort namespace identity or ownership changed')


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
        self.connect(directory)
        self.verify_namespace()

    def connect(self, directory):
        self.env = dict(os.environ, KUBECONFIG=str(directory / 'kubeconfig'),
                        CLOUDSDK_CONTAINER_USE_APPLICATION_DEFAULT_CREDENTIALS='false')
        base.run(['gcloud', 'container', 'clusters', 'get-credentials', self.cluster,
                  '--project=' + self.project, '--location=' + self.location,
                  '--dns-endpoint', '--quiet'], env=self.env)
        self.prefix = ['kubectl', '--context=gke_' + self.project + '_' + self.location + '_' + self.cluster,
                       '--request-timeout=30s']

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
        components = {'native-agent': 'agent', 'delivery-thread-owner': 'agent', 'studio': 'studio', 'studio-proxy': 'nginx',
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
                if row['name'] == 'delivery-thread-owner':
                    require(meta.get('name') == 'delivery-thread-owner-0'
                            and meta.get('labels', {}).get('app.kubernetes.io/name') == 'delivery-thread-owner'
                            and any(owner.get('apiVersion') == 'apps/v1' and owner.get('kind') == 'StatefulSet'
                                    and owner.get('name') == 'delivery-thread-owner' and owner.get('controller') is True
                                    and re.fullmatch(r'[a-f0-9-]{36}', str(owner.get('uid', '')))
                                    for owner in meta.get('ownerReferences', [])),
                            'Delivery owner is not the exact enrolled StatefulSet workload')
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
            # Helper steps that copy files before a pod starts run the nginx image. Once
            # Studio runs its proxy itself, they are where that image still runs.
            nginx = expected_pins.get('nginx')
            nginx_proof = self.image_proofs[(nginx['uri'], nginx['sha256'], nginx['bytes'])] if nginx else {}
            for row in pod.get('status', {}).get('initContainerStatuses', []):
                declared = next((container.get('image', '') for container in pod.get('spec', {}).get('initContainers', [])
                                 if container.get('name') == row.get('name')), '')
                if not nginx or '@sha256:' not in declared or canonical_image(declared) != nginx_proof.get('root_reference'):
                    continue
                require(isinstance(row.get('state', {}).get('terminated'), dict)
                        and row['state']['terminated'].get('exitCode') == 0
                        and any(str(row.get('imageID', '')).endswith('sha256:' + digest)
                                for digest in (snapshot['artifact_digests'].get('nginx'), nginx_proof['platform_sha256'])),
                        'Init container differs from signed release artifact')
                seen.add('nginx')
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
        cohort = self.context.get('release_cohort')
        expected = 'platform-access'
        if cohort:
            require(cohort['release_id'] == self.context['release_id']
                    and str(cohort['workflow_run_id']) == str(self.context['workflow_run_id']),
                    'Access forwarding cohort differs from release enrollment')
            row = next(row for row in cohort_namespaces(cohort) if row['cluster'] == 'systems')
            expected = row['name']
            namespace = json.loads(base.run(self.prefix + ['--namespace=' + expected, 'get', 'namespace',
                expected, '-o=json'], env=self.env))
            verify_cohort_namespace(namespace.get('metadata', {}), cohort, row)
        require(set(route) == {'namespace', 'service', 'port'}
                and route['namespace'] == expected and route['service'] == 'sandbox-access'
                and type(route['port']) is int and 0 < route['port'] <= 65535,
                'Access forwarding must name the trusted platform service')
        service = json.loads(base.run(self.prefix + ['--namespace=' + expected, 'get', 'service',
            'sandbox-access', '-o=json'], env=self.env))
        require(service.get('metadata', {}).get('namespace') == expected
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


class CohortCluster(Cluster):
    def __init__(self, descriptor, row, proofs, directory):
        self.descriptor, self.row = descriptor, row
        self.namespace = row['name']
        connection = descriptor[row['cluster']]
        self.project, self.location, self.cluster = (connection[key] for key in ('project_id', 'location', 'cluster'))
        require(re.fullmatch(r'[a-z][a-z0-9-]{4,28}[a-z0-9]', self.project)
                and re.fullmatch(r'[a-z][a-z0-9-]{1,40}', self.location)
                and re.fullmatch(r'[a-z][a-z0-9-]{1,39}', self.cluster), 'Invalid cohort cluster connection')
        self.image_proofs = proofs
        self.connect(directory)
        self.verify_namespace()

    def verify_namespace(self):
        verify_cohort_namespace(self.get('namespace', self.namespace).get('metadata', {}), self.descriptor, self.row)

    def verify_release(self):
        self.verify_namespace()
        pods = self.get('pods').get('items', [])
        require(0 < len(pods) <= 32, 'Unexpected cohort pod population')
        roles = {'sandbox-access': 'access', 'sandbox-preview': 'preview', 'tls-proxy': 'nginx',
                 'proxy': 'nginx', 'private-config': 'nginx', 'identity-files': 'nginx', 'gateway': 'gateway',
                 'bootstrap': 'gateway', 'trust': 'adapter', 'kata-adapter': 'adapter', 'controller': 'adapter',
                 'model-broker': 'broker', 'broker-runtime-files': 'materializer',
                 'standard-gateway': 'standard-gateway', 'credential-relay': 'credential-relay'}
        seen = set()
        allowed = {'access', 'preview', 'nginx'} if self.row['cluster'] == 'systems' else {'gateway', 'adapter'}
        if self.row['cluster'] == 'systems' and 'broker' in self.image_proofs:
            allowed |= {'broker', 'materializer'}
        if self.row['cluster'] == 'sandboxes' and 'standard-gateway' in self.image_proofs:
            allowed |= {'standard-gateway', 'credential-relay'}
        for pod in pods:
            metadata, spec, status = (pod.get(key, {}) for key in ('metadata', 'spec', 'status'))
            require(metadata.get('namespace') == self.namespace and metadata.get('uid')
                    and not metadata.get('deletionTimestamp') and status.get('phase') in ('Running', 'Succeeded'),
                    'Cohort pod is unhealthy or outside its namespace')
            owners = metadata.get('ownerReferences', [])
            require(len(owners) == 1 and owners[0].get('controller') is True
                    and owners[0].get('kind') in ('ReplicaSet', 'StatefulSet', 'Job')
                    and re.fullmatch(r'[a-f0-9-]{36}', owners[0].get('uid', '')),
                    'Cohort pod is missing its workload owner')
            require(not spec.get('ephemeralContainers') and not status.get('ephemeralContainerStatuses'),
                    'Unexpected cohort ephemeral container')
            for spec_key, status_key in (('containers', 'containerStatuses'), ('initContainers', 'initContainerStatuses')):
                containers = spec.get(spec_key, [])
                rows = {row['name']: row for row in status.get(status_key, [])}
                require(len(rows) == len(containers), 'Cohort container status is incomplete')
                for container in containers:
                    name, role = container['name'], roles.get(container['name'])
                    require(role in allowed and name in rows, 'Unexpected cohort container')
                    row, proof = rows[name], self.image_proofs[role]
                    running = spec_key == 'containers' and status['phase'] == 'Running' or container.get('restartPolicy') == 'Always'
                    state = row.get('state', {})
                    require((running and row.get('ready') and 'running' in state)
                            or (not running and state.get('terminated', {}).get('exitCode') == 0),
                            'Cohort container is not healthy')
                    image_id = row.get('imageID', '').rsplit('@sha256:', 1)[-1]
                    require(canonical_image(container['image']) == proof['root_reference']
                            and image_id in (proof['root_reference'].rsplit(':', 1)[1], proof['platform_sha256']),
                            'Cohort dependency image differs from its pin')
                    seen.add(role)
        require(seen == allowed, 'Cohort dependency coverage is incomplete')
        return None, pods


def snapshot_cohort(descriptor, images, directory):
    required = {'access', 'preview', 'gateway', 'adapter', 'nginx'}
    broker = {'broker', 'materializer'}
    standard = {'standard-gateway', 'credential-relay'}
    require(isinstance(images, dict)
            and set(images) in (required, required | broker, required | standard, required | broker | standard),
            'All five cohort pins and complete optional broker/materializer and normal runtime pairs are required')
    rows = cohort_namespaces(descriptor)
    proofs = {name: dependency_proof(reference) for name, reference in images.items()}
    namespaces = []
    for row in rows:
        with tempfile.TemporaryDirectory(prefix='cohort-baseline-', dir=directory) as path:
            cluster = CohortCluster(descriptor, row, proofs, Path(path))
            _, pods = cluster.verify_release()
            namespaces.append({'resource': row, 'pods': pod_state(pods)})
    return {'release_id': descriptor['release_id'], 'workflow_run_id': str(descriptor['workflow_run_id']),
            'descriptor': descriptor, 'started_at': int(time.time()), 'dependency_images': images,
            'image_proofs': proofs, 'namespaces': namespaces}


def collect_cohort(descriptor, images, baseline, started_at, ended_at, directory):
    require(0 < baseline['started_at'] <= started_at <= ended_at <= time.time() + 5
            and baseline['descriptor'] == descriptor and baseline['dependency_images'] == images,
            'Missing current cohort observation baseline')
    rows = cohort_namespaces(descriptor)
    require([item['resource'] for item in baseline['namespaces']] == rows, 'Cohort namespace baseline changed')
    results = []
    for row, before in zip(rows, baseline['namespaces']):
        with tempfile.TemporaryDirectory(prefix='cohort-evidence-', dir=directory) as path:
            cluster = CohortCluster(descriptor, row, baseline['image_proofs'], Path(path))
            results.append({**collect_cluster(cluster, before, started_at, ended_at),
                'release_id': descriptor['release_id'], 'workflow_run_id': str(descriptor['workflow_run_id']),
                'namespace_uid': row['uid'], 'cluster': descriptor[row['cluster']], 'baseline': baseline})
    return results


def pod_state(pods):
    return [{'name': pod['metadata']['name'], 'uid': pod['metadata']['uid'],
             'owner_references': pod['metadata'].get('ownerReferences', []),
             'containers': [{'name': row['name'], 'restart_count': row.get('restartCount', 0),
                             'image_id': row.get('imageID'), 'last_state': row.get('lastState', {})}
                            for row in [*pod.get('status', {}).get('containerStatuses', []),
                                        *pod.get('status', {}).get('initContainerStatuses', [])]]}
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


ERROR_LEVELS = ('error', 'fatal', 'critical', 'panic', 'emergency', 'alert')
BENIGN_LEVELS = ('trace', 'debug', 'info')
CRASH_PATTERN = (r'^(?:[\dTZ:.+-]+\s+)?(?:error|fatal|panic|traceback)\b|^thread .+ panicked at'
                 r'|(?:server|worker) process.*(?:terminated by signal|exited with code [1-9])')
LOGFMT_FIELD = re.compile(r'(?:^|\s)([A-Za-z_][A-Za-z_0-9]*)=(?:"((?:[^"\\]|\\.)*)"|(\S+))')
FORMATTED_LEVELS = (
    r'^\d{4}-\d{2}-\d{2} \S+ \S+ \[\d+\] (DEBUG[1-5]?|INFO|NOTICE|LOG|WARNING|ERROR|FATAL|PANIC):',
    r'^\d{4}/\d{2}/\d{2} \S+ \[(debug|info|notice|warn|error|crit|alert|emerg)\]',
    r'^[\dTZ:.+-]+\s+(TRACE|DEBUG|INFO|WARN|ERROR|FATAL|PANIC)\b',
)


def application_fields(message):
    message = re.sub(r'\x1b\[[0-9;]*m', '', message)
    try:
        value = json.loads(message)
    except ValueError:
        # Consume quoted values as one field: text inside msg="..." is not a level/status.
        fields = {match[1].lower(): match[2] if match[2] is not None else match[3]
                  for match in LOGFMT_FIELD.finditer(message)}
        if not any(name in fields for name in ('level', 'severity')):
            for pattern in FORMATTED_LEVELS:
                match = re.search(pattern, message, re.I)
                if match:
                    level = match[1].lower()
                    fields['level'] = {'notice': 'info', 'log': 'info', 'crit': 'critical',
                                       'emerg': 'emergency'}.get(level, re.sub(r'^debug[1-5]$', 'debug', level))
                    break
        return fields
    return value if isinstance(value, dict) else {}


def server_error(status):
    return (type(status) is int and 500 <= status <= 599
            or isinstance(status, str) and re.fullmatch(r'5[0-9]{2}', status) is not None)


def unexpected(message):
    value = application_fields(message)
    return (any(str(value.get(key, '')).lower() in ERROR_LEVELS for key in ('level', 'severity'))
            or value.get('error') not in (None, False, '')
            or any(server_error(value.get(key)) for key in ('status_code', 'status', 'http_status'))
            or bool(re.search(CRASH_PATTERN, message, re.I)))


def cloud_failure(entry):
    messages = ([json.dumps(entry['jsonPayload'])] if isinstance(entry.get('jsonPayload'), dict) else [])
    messages += [entry['textPayload']] if isinstance(entry.get('textPayload'), str) else []
    if server_error((entry.get('httpRequest') or {}).get('status')) or any(map(unexpected, messages)):
        return True
    fields = [application_fields(message) for message in messages]
    levels = [str(value[key]).lower() for value in fields for key in ('level', 'severity') if key in value]
    return (not levels or any(level not in BENIGN_LEVELS for level in levels)) and entry.get('severity') in (
        'ERROR', 'CRITICAL', 'ALERT', 'EMERGENCY')


def cloud_failure_filter():
    levels = lambda names: '(?i)^(' + '|'.join(names) + ')$'
    # Logging filter string parsing differs from Python's; POSIX classes avoid
    # backslash escapes being interpreted before the RE2 matcher sees them.
    logfmt = lambda fields, values: r'(?i)(^|[[:space:]])(' + fields + r')=(' + values + r'|"(' + values + r')")([[:space:]]|$)'
    ansi = r'([[:cntrl:]][[][0-9;]*m)*'
    formatted = lambda postgres, nginx, trace: [
        r'(?i)^[0-9]{4}-[0-9]{2}-[0-9]{2} [^ ]+ [^ ]+ .[0-9]+. (' + postgres + '):',
        r'(?i)^[0-9]{4}/[0-9]{2}/[0-9]{2} [^ ]+ .(' + nginx + ').',
        '(?i)^' + ansi + '[0-9TZ:.+-]+' + ansi + '[[:space:]]+' + ansi
        + '[[:space:]]*(' + trace + ')' + ansi + '([[:space:]]|$)',
    ]
    benign_formats = formatted('DEBUG[1-5]?|INFO|NOTICE|LOG', 'debug|info|notice', 'TRACE|DEBUG|INFO')
    error_formats = formatted('ERROR|FATAL|PANIC', 'error|crit|alert|emerg', 'ERROR|FATAL|PANIC')
    benign = ' OR '.join(['jsonPayload.' + field + ' =~ ' + json.dumps(levels(BENIGN_LEVELS))
                         for field in ('level', 'severity')] + [
                             'textPayload =~ ' + json.dumps(logfmt('level|severity', '|'.join(BENIGN_LEVELS)))]
                         + ['textPayload =~ ' + json.dumps(pattern) for pattern in benign_formats])
    failures = ['jsonPayload.' + field + ' =~ ' + json.dumps(levels(ERROR_LEVELS))
                for field in ('level', 'severity')]
    failures += ['textPayload =~ ' + json.dumps(logfmt('level|severity', '|'.join(ERROR_LEVELS))),
                 'textPayload =~ ' + json.dumps(logfmt('status|status_code|http_status', '5[0-9]{2}')),
                 'textPayload =~ ' + json.dumps(r'(?i)^([0-9TZ:.+-]+[[:space:]]+)?(error|fatal|panic|traceback)([[:space:]:]|$)|^thread .+ panicked at|(?:server|worker) process.*(?:terminated by signal|exited with code [1-9])'),
                 '(jsonPayload.error:* AND NOT jsonPayload.error=NULL_VALUE '
                 'AND NOT jsonPayload.error=false AND NOT jsonPayload.error="")']
    failures += ['(' + field + '>=500 AND ' + field + '<600)' for field in (
        'jsonPayload.status', 'jsonPayload.status_code', 'jsonPayload.http_status', 'httpRequest.status')]
    failures += ['textPayload =~ ' + json.dumps(pattern) for pattern in error_formats]
    return '((severity>=ERROR AND NOT (' + benign + ')) OR ' + ' OR '.join(failures) + ')'


def cloud_logs(cluster, started_at, ended_at):
    instant = lambda value: datetime.datetime.fromtimestamp(value, datetime.timezone.utc).isoformat().replace('+00:00', 'Z')
    labels = {'project_id': cluster.project, 'location': cluster.location,
              'cluster_name': cluster.cluster, 'namespace_name': cluster.namespace}
    query = ' AND '.join(['resource.type="k8s_container"',
        *['resource.labels.' + key + '=' + json.dumps(value) for key, value in labels.items()],
        'timestamp>=' + json.dumps(instant(started_at)), 'timestamp<=' + json.dumps(instant(ended_at)),
        cloud_failure_filter()])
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
                        and started_at <= timestamp(entry['timestamp']) <= ended_at,
                        'Cloud log escaped the candidate interval or namespace')
            entries = [entry for entry in entries if cloud_failure(entry)]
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
        return {**collect_cluster(cluster, baseline, started_at, ended_at),
                'tenant_id': cluster.tenant, 'installation_id': context['identity']['installation_id'],
                'manifest_digest': context['digest']}


def collect_cluster(cluster, baseline, started_at, ended_at):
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
    owners_before = {pod['name']: pod.get('owner_references', []) for pod in baseline['pods']}
    for pod in current:
        if owners_before.get(pod['name']) != pod['owner_references']:
            restarts.append({'pod': pod['name'], 'error': 'workload_owner_changed'})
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
    return {'namespace': cluster.namespace,
            'started_at': started_at, 'ended_at': ended_at, 'logs': logs, 'restarts': restarts,
            'raw_logs': raw, 'pods': current, 'events': events, 'cloud_logs': cloud,
            'image_proofs': list(cluster.image_proofs.values())}
