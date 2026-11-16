"""Synchronous configuration of explicitly enrolled production release tenants."""
import base64
import copy
import hashlib
import importlib.util
import json
from pathlib import Path
import re
import tempfile
import sys
import subprocess
import threading
import time
import uuid
import urllib.request

import release_fixture_kubernetes as kube
import release_fixture_transport as transport

require = transport.require
# The broker's Pod is ready when the /readyz read starts, so its port-forward prints its
# port within seconds; this bounds a kubectl that never does, well inside the setup deadline.
BROKER_READYZ_SECONDS = 30
VERTEX_MODELS = ('gemini-4-hydrogen', 'gemini-4-carbon', 'gemini-4-argon')
KNOWLEDGE = {'endpoint': 'SYSTEM_KNOWLEDGE_S3_ENDPOINT', 'bucket': 'SYSTEM_KNOWLEDGE_S3_BUCKET',
             'access_key': 'SYSTEM_KNOWLEDGE_S3_ACCESS_KEY', 'secret_key': 'SYSTEM_KNOWLEDGE_S3_SECRET_KEY',
             'region': 'SYSTEM_KNOWLEDGE_S3_REGION'}
OBSOLETE = {'STUDIO_MODEL_BROKER_AUTHORITY', 'STUDIO_MODEL_TENANT_ID', 'STUDIO_MODEL_INTERACTIVE_POLICY_JSON'}
MARKER = 'platform.tryhamster.dev/release-tenant-setup'


def validate(config, context, protected, expires):
    require(isinstance(config, dict) and set(config) <= {'release_id', 'workflow_run_id', 'knowledge', 'vertex', 'broker'},
            'Unknown release tenant setup field')
    release, tenant = context['release_id'], context['identity']['tenant_id']
    require(re.fullmatch(r'[a-f0-9]{64}', release) and config.get('release_id') == release
            and str(config.get('workflow_run_id')) == str(context['workflow_run_id']), 'Tenant setup owner changed')
    role = tenant.removeprefix('rt-' + release[:12] + '-')
    require(tenant == 'rt-' + release[:12] + '-' + role and tenant not in protected
            and role in ('p', 'e1', 'e2') and context['stage'] == ('developer-preview' if role == 'p' else 'early-release')
            and context['identity']['target'] == kube.TARGET, 'Tenant setup requires an enrolled preview or early tenant')
    operation = str(uuid.UUID(bytes=hashlib.sha256(
        f"{release}:{context['workflow_run_id']}:{tenant}:provision".encode()).digest()[:16]))
    require(context['identity']['operation_id'] == operation, 'Tenant setup operation changed')
    require(type(expires) is int and time.time() < expires <= time.time() + 7200, 'Tenant setup lease expired')
    knowledge = config.get('knowledge', {})
    require(isinstance(knowledge, dict) and set(knowledge) <= {'rt-' + release[:12] + '-' + r for r in ('p', 'e1', 'e2')},
            'Knowledge configuration contains a foreign tenant')
    if knowledge:
        values = knowledge.get(tenant)
        require(isinstance(values, dict) and set(values) == set(KNOWLEDGE)
                and all(isinstance(v, str) and 0 < len(v) <= 8192 and '\x00' not in v for v in values.values()),
                'Complete tenant Knowledge configuration required')
        from urllib.parse import urlsplit
        endpoint = urlsplit(values['endpoint'])
        require(endpoint.scheme == 'https' and endpoint.hostname and not endpoint.username and not endpoint.password
                and not endpoint.query and not endpoint.fragment and endpoint.path in ('', '/'), 'Invalid Knowledge HTTPS origin')
    vertex, broker = config.get('vertex'), config.get('broker')
    require((vertex is None) == (broker is None), 'Vertex and isolated broker configuration must be supplied together')
    if vertex is not None:
        # `hosted_coding`: the operator's off-switch for the built-in coding session (on unless false).
        require(isinstance(vertex, dict) and {'binding', 'policy'} <= set(vertex) <= {'binding', 'policy', 'hosted_coding'}
                and type(vertex.get('hosted_coding', False)) is bool
                and set(vertex['binding']) == {'project_id', 'location', 'model_id', 'service_account'}, 'Invalid Vertex configuration')
        binding = vertex['binding']
        require(re.fullmatch(r'[a-z][a-z0-9-]{4,28}[a-z0-9]', binding['project_id'])
                and binding['location'] == 'global' and binding['model_id'] in VERTEX_MODELS
                and re.fullmatch(r'[a-z][a-z0-9-]{4,28}[a-z0-9]@' + re.escape(binding['project_id']) + r'\.iam\.gserviceaccount\.com', binding['service_account']),
                'Invalid existing Vertex identity')
        policy = vertex['policy']
        limits = {'max_calls': (1, 100), 'max_input_bytes': (1024, 67108864), 'max_output_bytes': (1024, 16777216),
                  'max_output_tokens': (1, 65536), 'duration_seconds': (60, 3600)}
        aggregate = {'max_calls': (1, 10000), 'max_input_bytes': (1024, 1073741824),
                     'max_output_bytes': (1024, 268435456), 'window_seconds': (60, 3600)}
        require(isinstance(policy, dict) and set(limits) | {'aggregate'} <= set(policy) <= set(limits) | {'aggregate', 'coding'}
                and isinstance(policy['aggregate'], dict) and set(policy['aggregate']) == set(aggregate), 'Invalid Vertex policy')
        for values, bounds in ((policy, limits), (policy['aggregate'], aggregate)):
            require(all(type(values[k]) is int and lo <= values[k] <= hi for k, (lo, hi) in bounds.items()), 'Unbounded Vertex policy')
        # The optional built-in coding budget: every field optional, Studio's `Coding::valid` ranges.
        if 'coding' in policy:
            coding = policy['coding']
            bounds = {'max_calls': (1, 1000), 'max_output_tokens': (1, 64000), 'duration_seconds': (60, 3600),
                      'max_input_bytes': (1024, 67108864), 'max_output_bytes': (1024, 16777216)}
            require(isinstance(coding, dict) and set(coding) <= set(bounds) | {'aggregate'}
                    and (isinstance(coding.get('aggregate', {}), dict) and set(coding.get('aggregate', {})) <= {'max_calls'}),
                    'Invalid Vertex coding policy')
            for values, ranges in ((coding, bounds), (coding.get('aggregate', {}), {'max_calls': (1, 10000)})):
                require(all(type(values[k]) is int and lo <= values[k] <= hi for k, (lo, hi) in ranges.items() if k in values),
                        'Unbounded Vertex coding policy')
        require(isinstance(broker, dict) and set(broker) == {'url', 'ca_pem'}
                and broker['url'] == 'https://model-broker.release-' + release[:12] + '-services.svc.cluster.local'
                and isinstance(broker['ca_pem'], str) and '-----BEGIN CERTIFICATE-----' in broker['ca_pem']
                and 'PRIVATE KEY' not in broker['ca_pem'], 'Broker must be the isolated release service with public CA')
    require(knowledge or vertex is not None, 'Empty tenant setup configuration')


def model_connection_id(tenant, organization):
    """The platform connection id Studio derives on the organization's first model call.

    Same formula as Studio's `connections::platform_connection_id`
    (apps/studio/server/src/model_access/connections.rs); both must name the same id."""
    return str(uuid.uuid5(uuid.NAMESPACE_URL, f'model-connection/google.vertex.chat/{tenant}/{uuid.UUID(organization)}'))


def object_get(cluster, kind, name):
    value = json.loads(transport.run(cluster.prefix + ['--namespace=' + cluster.namespace, 'get', kind, name, '-o=json'], env=cluster.env))
    metadata = value.get('metadata', {})
    require(metadata.get('namespace') == cluster.namespace and metadata.get('name') == name
            and metadata.get('uid') and metadata.get('resourceVersion') and not metadata.get('deletionTimestamp'),
            'Tenant setup resource ownership changed')
    return value


def patch(cluster, kind, name, before, path, value, directory):
    if before.get(path[1:]) == value:
        return before
    operations = [{'op': 'test', 'path': '/metadata/uid', 'value': before['metadata']['uid']},
                  {'op': 'test', 'path': '/metadata/resourceVersion', 'value': before['metadata']['resourceVersion']},
                  {'op': 'add', 'path': path, 'value': value}]
    with tempfile.NamedTemporaryFile(mode='w', dir=directory, prefix='setup-', suffix='.json') as handle:
        json.dump(operations, handle)
        handle.flush()
        changed = json.loads(transport.run(cluster.prefix + ['--namespace=' + cluster.namespace, 'patch', kind, name,
            '--type=json', '--patch-file=' + handle.name, '-o=json'], env=cluster.env))
    expected = {**before, path[1:]: value}
    require(changed.get(path[1:]) == expected[path[1:]] and changed['metadata']['uid'] == before['metadata']['uid'],
            'Tenant setup patch changed unexpected fields')
    return changed


def environment(spec, container_name, values, remove=()):
    result = copy.deepcopy(spec)
    matches = [c for c in result['template']['spec']['containers'] if c['name'] == container_name]
    require(len(matches) == 1, 'Expected exactly one tenant application container')
    container = matches[0]
    existing = container.get('env', [])
    require(len({item['name'] for item in existing}) == len(existing), 'Duplicate application environment')
    retained = [item for item in existing if item['name'] not in set(values) | set(remove)]
    container['env'] = retained + [{'name': key, **value} for key, value in sorted(values.items())]
    annotations = result['template'].setdefault('metadata', {}).setdefault('annotations', {})
    annotations.pop(MARKER, None)
    annotations[MARKER] = hashlib.sha256(json.dumps(result, sort_keys=True).encode()).hexdigest()
    return result


def broker_network(context, cluster, directory):
    """Permit only this enrolled tenant's trusted clients and owned broker."""
    identity = context['identity']
    namespace = cluster.namespace
    peer = {'namespaceSelector': {'matchLabels': {'kubernetes.io/metadata.name':
            'release-' + context['release_id'][:12] + '-services'}},
            'podSelector': {'matchLabels': {'app.kubernetes.io/name': 'cohort-model-broker'}}}
    owners = {'app.kubernetes.io/name': ['native-agent', 'delivery-thread-owner']}
    specs = {
        'release-model-broker-egress': {'podSelector': {'matchExpressions': [
            {'key': key, 'operator': 'In', 'values': values} for key, values in owners.items()]},
            'policyTypes': ['Egress'], 'egress': [{'to': [peer], 'ports': [{'port': 8443, 'protocol': 'TCP'}]}]},
        'release-model-broker-ingress': {'podSelector': {'matchLabels': {'app.kubernetes.io/name': 'studio'}},
            'policyTypes': ['Ingress'], 'ingress': [{'from': [peer], 'ports': [{'port': 8443, 'protocol': 'TCP'}]}]}}
    result = []
    for name, spec in specs.items():
        annotations = {'platform.tryhamster.dev/release-id': context['release_id'],
                       'platform.tryhamster.dev/workflow-run': str(context['workflow_run_id'])}
        raw = transport.run(cluster.prefix + ['--namespace=' + namespace, 'get', 'networkpolicy', name,
                                              '--ignore-not-found', '-o=json'], env=cluster.env)
        before = json.loads(raw) if raw.strip() else None
        if before is not None:
            require(before.get('spec') == spec and before.get('metadata', {}).get('annotations') == annotations
                    and before['metadata'].get('namespace') == namespace
                    and before['metadata'].get('ownerReferences') == [{'apiVersion': 'v1', 'kind': 'Namespace',
                         'name': namespace, 'uid': identity['installation_id']}], 'Existing broker policy has a different owner or scope')
        else:
            value = dict(apiVersion='networking.k8s.io/v1', kind='NetworkPolicy', spec=spec,
                         metadata=dict(name=name, namespace=namespace, annotations=annotations,
                         ownerReferences=[dict(apiVersion='v1', kind='Namespace', name=namespace,
                                               uid=identity['installation_id'])]))
            with tempfile.NamedTemporaryFile(mode='w', dir=directory, prefix='network-', suffix='.json') as handle:
                json.dump(value, handle); handle.flush()
                before = json.loads(transport.run(cluster.prefix + ['--namespace=' + namespace, 'create',
                    '-f', handle.name, '-o=json'], env=cluster.env))
        require(before.get('metadata', {}).get('uid'), 'Broker policy identity missing')
        result.append({'name': name, 'uid': before['metadata']['uid']})
    return result


def prepare(context, config, enrollment, protected, expires, directory, *, sre_root=None):
    """Finish configuration and rollout before the existing smoke/observation sequence."""
    if config is None:
        return None
    validate(config, context, protected, expires)
    lease = enrollment.get('enrollment', {})
    require(enrollment.get('tenant_id') == context['identity']['tenant_id']
            and enrollment.get('operation_id') == context['identity']['operation_id']
            and lease.get('schema_version') == 1 and lease.get('purpose') == 'release_qualification'
            and lease.get('release_id') == context['release_id']
            and str(lease.get('workflow_run_id')) == str(context['workflow_run_id'])
            and lease.get('stage') == context['stage'] and lease.get('candidate_digest') == context['digest']
            and type(lease.get('expires_at')) is int and time.time() < lease['expires_at'] == expires,
            'Tenant setup enrollment changed or expired')
    directory = Path(directory) / (context['identity']['tenant_id'] + '-setup')
    directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    cluster = kube.Cluster(context, directory)
    original, _ = cluster.verify_release()
    tenant = context['identity']['tenant_id']
    studio = object_get(cluster, 'deployment', 'studio')
    network_policies = []
    studio_values = {}
    secret = object_get(cluster, 'secret', 'studio-env')
    data = dict(secret.get('data', {}))
    if config.get('vertex'):
        data = {key: value for key, value in data.items() if key not in OBSOLETE}
    if config.get('knowledge'):
        selected = config['knowledge'][tenant]
        data = {**data, **{env: base64.b64encode(selected[key].encode()).decode() for key, env in KNOWLEDGE.items()}}
        # EnvFrom values require a rollout, without exposing their contents in the receipt.
        studio_values = {env: {'valueFrom': {'secretKeyRef': {'name': 'studio-env', 'key': env}}} for env in KNOWLEDGE.values()}
    organization = None
    if config.get('vertex'):
        # The broker entry names the connection Studio derives for this organization.
        configured = data.get('STUDIO_BOOTSTRAP_ORGANIZATION_ID', '')
        require(re.fullmatch(r'[A-Za-z0-9+/]+=*', configured), 'Tenant Studio has no configured organization')
        organization = base64.b64decode(configured).decode()
        require(re.fullmatch(r'[0-9a-fA-F]{8}(-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}', organization), 'Tenant Studio has no configured organization')
        organization = str(uuid.UUID(organization))
        ca = cluster.object('configmap', 'platform-ca').get('data', {}).get('ca.crt', '')
        require(config['broker']['ca_pem'].strip() in ca, 'Tenant trust does not include the isolated broker CA')
        authority = cluster.object('secret', 'model-broker-authority')
        require(authority.get('data', {}).get('authority'), 'Tenant model broker authority is absent')
        studio_values.update({
            # Release-test tenants run the hosted mode: the cohort broker entry names only the
            # derived connection, so the binding says so, as the hosted blueprint's does.
            'STUDIO_VERTEX_BINDING_JSON': {'value': json.dumps({'tenant_id': tenant, 'binding': config['vertex']['binding'], 'platform_connection': 'derived'}, sort_keys=True)},
            'STUDIO_VERTEX_POLICY_JSON': {'value': json.dumps(config['vertex']['policy'], sort_keys=True)},
            'STUDIO_VERTEX_TRANSPORT': {'value': 'broker'},
            # Temporary off-switch, on unless the release configuration turns it off.
            'STUDIO_HOSTED_CODING': {'value': '1' if config['vertex'].get('hosted_coding', True) else '0'},
            'STUDIO_VERTEX_BROKER_AUTHORITY': {'valueFrom': {'secretKeyRef': {'name': 'model-broker-authority', 'key': 'authority'}}}})
        agent = object_get(cluster, 'statefulset', 'native-agent')
        current = next(c for c in agent['spec']['template']['spec']['containers'] if c['name'] == 'native-agent')
        declared = {e['name']: e.get('value') for e in current.get('env', [])}
        require(declared.get('SYSTEM_AGENT_MODEL_PROVIDER') == 'vertex'
                and declared.get('SYSTEM_AGENT_MODEL_ID') == config['vertex']['binding']['model_id'], 'Existing Agent model selection differs')
        agent_spec = environment(agent['spec'], 'native-agent', {
            'SYSTEM_AGENT_MODEL_BROKER_URL': {'value': config['broker']['url']},
            'SYSTEM_AGENT_MODEL_BROKER_CA_FILE': {'value': '/etc/platform/ca.crt'}})
        owner = object_get(cluster, 'statefulset', 'delivery-thread-owner')
        owner_spec = environment(owner['spec'], 'delivery-thread-owner', {
            'SYSTEM_AGENT_MODEL_BROKER_URL': {'value': config['broker']['url']},
            'SYSTEM_AGENT_MODEL_BROKER_CA_FILE': {'value': '/etc/platform/ca.crt'}})
        network_policies = broker_network(context, cluster, directory)
    studio_spec = environment(studio['spec'], 'studio', studio_values, OBSOLETE if config.get('vertex') else ())
    # Include secret-value changes in restart identity; never persist the plaintext values.
    studio_spec['template']['metadata']['annotations'][MARKER] = hashlib.sha256(json.dumps(config, sort_keys=True).encode()).hexdigest()
    if secret is not None:
        patch(cluster, 'secret', 'studio-env', secret, '/data', data, directory)
    if config.get('vertex'):
        patch(cluster, 'statefulset', 'native-agent', agent, '/spec', agent_spec, directory)
        patch(cluster, 'statefulset', 'delivery-thread-owner', owner, '/spec', owner_spec, directory)
    patch(cluster, 'deployment', 'studio', studio, '/spec', studio_spec, directory)
    workloads = [('deployment', 'studio', studio, studio_spec)]
    if config.get('vertex'):
        workloads.extend([('statefulset', 'native-agent', agent, agent_spec),
                          ('statefulset', 'delivery-thread-owner', owner, owner_spec)])
    deadline = min(expires, time.time() + 300)
    for kind, name, before, expected in workloads:
        while True:
            require(time.time() < deadline, 'Tenant setup rollout did not become ready before its deadline')
            after = object_get(cluster, kind, name)
            require(after['metadata']['uid'] == before['metadata']['uid'] and after['spec'] == expected,
                    'Tenant application changed during setup rollout')
            status, replicas = after.get('status', {}), expected.get('replicas', 1)
            ready = (status.get('observedGeneration', 0) >= after['metadata'].get('generation', 1)
                     and status.get('updatedReplicas', 0) == status.get('readyReplicas', 0) == replicas)
            ready = ready and (status.get('availableReplicas', 0) == replicas if kind == 'deployment'
                               else status.get('currentRevision') == status.get('updateRevision'))
            if ready:
                break
            time.sleep(2)
    while any(pod.get('metadata', {}).get('deletionTimestamp') for pod in cluster.get('pods').get('items', [])):
        require(time.time() < deadline, 'Old tenant pods did not terminate before setup deadline')
        time.sleep(2)
    broker_receipt = write_broker_entry(context, config, cluster, directory, deadline, sre_root, organization) if config.get('vertex') else None
    installed, _ = cluster.verify_release()
    require(original == installed, 'Tenant release changed during setup')
    return {'tenant_id': tenant, 'namespace_uid': context['identity']['installation_id'], 'release_id': context['release_id'],
            'manifest_digest': context['digest'], 'stage': context['stage'], 'configured_at': int(time.time()),
            'configuration_sha256': hashlib.sha256(json.dumps(config, sort_keys=True).encode()).hexdigest(),
            'workloads': [kind + '/' + name for kind, name, _, _ in workloads], 'broker': broker_receipt,
            'network_policies': network_policies}


def write_broker_entry(context, config, cluster, directory, deadline, sre_root, organization):
    """Reuse the pinned SRE materializer, then name the connection Studio derives for the
    installation's configured organization, as a production tenant's entry does."""
    materializer = load_materializer(sre_root)
    descriptor = context.get('release_cohort')
    require(isinstance(descriptor, dict) and descriptor['release_id'] == context['release_id']
            and str(descriptor['workflow_run_id']) == str(context['workflow_run_id'])
            and time.time() < descriptor['expires_at'], 'Broker cohort is not the enrolled release')
    row = next(row for row in kube.cohort_namespaces(descriptor) if row['cluster'] == 'systems')
    cohort = copy.copy(cluster)
    cohort.namespace = row['name']
    namespace = cohort.get('namespace', row['name'])
    kube.verify_cohort_namespace(namespace['metadata'], descriptor, row)
    def owned(kind, name):
        value = object_get(cohort, kind, name)
        m = value['metadata']
        require(m.get('labels', {}).get('app.kubernetes.io/managed-by') == 'oss-release-cohort'
                and m.get('annotations', {}).get('platform.tryhamster.dev/release-id') == context['release_id']
                and m['annotations'].get('platform.tryhamster.dev/workflow-run') == str(context['workflow_run_id']),
                'Broker resource is not owned by the release')
        return value
    secret = owned('secret', 'model-broker-runtime')
    deployment = owned('deployment', 'cohort-model-broker')
    existing = {k: base64.b64decode(v, validate=True) for k, v in secret['data'].items()}
    current = materializer.initial(existing)
    allowed = {'rt-' + context['release_id'][:12] + '-' + role for role in ('p', 'e1', 'e2')}
    require({entry['tenant_id'] for entry in current['tenants']} <= allowed, 'Broker contains an unrelated tenant')
    tenant = context['identity']['tenant_id']
    class TenantMaterial:
        def existing(self, kind, namespace, name):
            require(kind == 'secret' and namespace == cluster.namespace
                    and name in ('model-broker-authority', 'model-broker-native', 'studio-tls'), 'Broker material read escaped enrolled tenant')
            return {k: base64.b64decode(v, validate=True) for k, v in cluster.object(kind, name)['data'].items()}
    placement = context.get('placement')
    require(isinstance(placement, dict), 'Broker materialization requires actual tenant placement')
    catalog = dict(tenant_id=tenant, desired='present', project_id=context['project_id'], placement=placement)
    values = materializer.build(TenantMaterial(), [tenant], lambda requested: catalog if requested == tenant else None, existing)
    parsed = json.loads(values['config.json'])
    binding = config['vertex']['binding']
    require(parsed['google_email'] == binding['service_account'], 'Broker Google identity differs from the existing Vertex binding')
    # Built here, not by oss-sre's helper, so the script works with any oss-sre revision that has the materializer.
    connection = dict(id=model_connection_id(context['identity']['tenant_id'], organization), revision=1, verified=True, federation=None,
                      google={k: binding[k] for k in ('project_id', 'location')}, models=list(VERTEX_MODELS))
    entry = next(item for item in parsed['tenants'] if item['tenant_id'] == tenant)
    require(entry['connections'] in ([], [connection]), 'Existing broker connection differs from the connection Studio derives')
    entry['connections'] = [connection]
    values['config.json'] = json.dumps(parsed, sort_keys=True, separators=(',', ':')).encode()
    encoded = {key: base64.b64encode(value).decode() for key, value in values.items()}
    expected = copy.deepcopy(deployment['spec'])
    digest = hashlib.sha256(values['config.json']).hexdigest()
    expected['template'].setdefault('metadata', {}).setdefault('annotations', {})['platform.tryhamster.dev/runtime-sha256'] = digest
    inits = [item for item in expected['template']['spec']['initContainers'] if item['name'] == 'broker-runtime-files']
    require(len(inits) == 1, 'Broker materializer container is absent')
    variables = inits[0].get('env', [])
    require(sum(item['name'] == 'MODEL_BROKER_CONFIG_SHA256' for item in variables) == 1, 'Broker materializer digest is ambiguous')
    inits[0]['env'] = [dict(name='MODEL_BROKER_CONFIG_SHA256', value=digest) if item['name'] == 'MODEL_BROKER_CONFIG_SHA256' else item for item in variables]
    patch(cohort, 'secret', 'model-broker-runtime', secret, '/data', encoded, directory)
    patch(cohort, 'deployment', 'cohort-model-broker', deployment, '/spec', expected, directory)
    while True:
        require(time.time() < deadline, 'Broker setup rollout exceeded its deadline')
        after = owned('deployment', 'cohort-model-broker')
        require(after['metadata']['uid'] == deployment['metadata']['uid'] and after['spec'] == expected, 'Broker changed during registration')
        status = after.get('status', {})
        if (status.get('observedGeneration', 0) >= after['metadata'].get('generation', 1)
                and status.get('readyReplicas') == status.get('updatedReplicas') == status.get('availableReplicas') == expected.get('replicas', 1)):
            break
        time.sleep(2)
    # The broker binds loopback and its Service admits only tenant namespaces, so read /readyz through a port-forward.
    forward = subprocess.Popen(cohort.prefix + ['--namespace=' + cohort.namespace, 'port-forward', '--address=127.0.0.1',
        'deployment/cohort-model-broker', ':8080'], env=cohort.env, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, start_new_session=True)
    try:
        printed = []
        reader = threading.Thread(target=lambda: printed.append(forward.stdout.readline()), daemon=True)
        reader.start()
        reader.join(BROKER_READYZ_SECONDS)
        port = re.match(rb'Forwarding from 127\.0\.0\.1:(\d+) ', printed[0]) if printed else None
        require(port, f'Model broker did not answer /readyz within {BROKER_READYZ_SECONDS} seconds: its port-forward did not start')
        try:
            with urllib.request.build_opener(urllib.request.ProxyHandler({})).open('http://127.0.0.1:' + port[1].decode() + '/readyz', timeout=10) as response:
                body = response.read(4097)
        except urllib.request.HTTPError as error:  # an image older than this script answers 503 until a connection is enrolled
            body = error.read(4097)
        except OSError:
            body = None
    finally:
        transport.stop(forward)
    require(body is not None, 'Model broker did not answer /readyz')
    try:
        ready = json.loads(body)
    except ValueError:
        ready = None
    require(isinstance(ready, dict) and 'configuration_sha256' in ready and 'tenants_skipped' in ready,
            "Model broker image is older than this script expects: its /readyz has no configuration_sha256 or tenants_skipped")
    require(ready.get('configuration_sha256') == digest, f"Model broker loaded configuration {ready.get('configuration_sha256')} instead of the one written ({digest})")
    require(ready.get('tenants_skipped') == 0, f"Model broker skipped {ready.get('tenants_skipped')} tenant entries of the configuration written; their tenant_skipped lines are in the broker log")
    return dict(namespace_uid=row['uid'], deployment_uid=deployment['metadata']['uid'],
                config_sha256=digest, organization_id=organization, connection_id=connection['id'], revision=1)


def load_materializer(sre_root):
    require(sre_root is not None, 'Pinned SRE materializer is required')
    tool = Path(sre_root).resolve() / 'scripts/materialize_model_broker.py'
    require(tool.is_file(), 'Pinned SRE broker materializer is absent')
    sys.path.insert(0, str(tool.parent))
    try:
        spec = importlib.util.spec_from_file_location('release_tenant_broker_materializer', tool)
        materializer = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(materializer)
    finally:
        sys.path.pop(0)
    return materializer
