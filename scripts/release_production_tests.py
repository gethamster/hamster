"""Production tenant steps for the existing signed track workflow.

The SRE rollout is the durable owner. This module performs only its next step;
tenant creation and deletion resume the same enrolled identities after a retry.
"""
import hashlib
import http.client
import ipaddress
import datetime
import json
import os
from pathlib import Path
import re
import select
import signal
import subprocess
import sys
import time
import uuid
import urllib.error
import urllib.parse
import urllib.request

import release_fixture_transport
import release_fixture_kubernetes
import release_tenant_setup
import release_test_manager

PRODUCER = 'gethamster/oss-system/.github/workflows/release-tracks.yml@refs/heads/main'
# docker-linux-arm64 is retired. Existing signed catalogs may still list it until the
# next publication; a new candidate must not.
TARGETS = {'kubernetes-linux-x86_64', 'local-darwin-arm64',
           'local-linux-x86_64', 'standalone-linux-x86_64'}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def configuration_payload(private_config, cohort_config='', test_manager='', tenant_setup=''):
    """Replace only public cohort settings, preserving the private test identities."""
    value = json.loads(private_config)
    require(isinstance(value, dict), 'Release test configuration must be an object')
    if cohort_config:
        cohort = json.loads(cohort_config)
        fields = {'preview_host_prefix', 'release_cohort', 'release_test_services', 'dependency_images'}
        require(isinstance(cohort, dict) and set(cohort) == fields,
                'Cohort settings must contain only the four public cohort fields')
        value.update(cohort)
    if test_manager:
        value['test_manager'] = json.loads(test_manager)
    if tenant_setup:
        setup = json.loads(tenant_setup)
        cohort = value.get('release_cohort')
        require(isinstance(setup, dict) and isinstance(cohort, dict),
                'Private tenant setup requires the owned release cohort')
        release, run = cohort.get('release_id'), cohort.get('workflow_run_id')
        require(isinstance(release, str) and re.fullmatch(r'[a-f0-9]{64}', release)
                and setup.get('release_id') == release
                and str(setup.get('workflow_run_id')) == str(run), 'Tenant setup owner changed')
        tenants = {'rt-' + release[:12] + '-' + role for role in ('p', 'e1', 'e2')}
        services = value.get('release_test_services') or {}
        require(set(services.get('tenant_ids', [])) == tenants
                and isinstance(setup.get('knowledge'), dict)
                and set(setup['knowledge']) == tenants, 'Tenant setup must cover exactly the enrolled test tenants')
        for tenant in sorted(tenants):
            role = tenant.rsplit('-', 1)[1]
            operation = str(uuid.UUID(bytes=hashlib.sha256(f"{release}:{run}:{tenant}:provision".encode()).digest()[:16]))
            context = dict(release_id=release, workflow_run_id=run,
                           stage='developer-preview' if role == 'p' else 'early-release',
                           identity=dict(tenant_id=tenant, operation_id=operation, target=release_tenant_setup.kube.TARGET))
            release_tenant_setup.validate(setup, context, value['protected_tenant_ids'], cohort['expires_at'])
        value['tenant_setup'] = setup
    return value


def retry_busy(busy_error, operation, *args, **kwargs):
    """Wait only for a confirmed busy fence, never an uncertain mutation."""
    deadline = time.monotonic() + 120
    while True:
        try:
            return operation(*args, **kwargs)
        except busy_error:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise
            time.sleep(min(3, remaining))
            if time.monotonic() >= deadline:
                raise


def retry_mutation(rollout, operation, *args, **kwargs):
    return retry_busy(rollout.publisher.BusyMutation, operation, *args, **kwargs)


def configuration():
    path = Path(os.environ['SYSTEM_RELEASE_TEST_CONFIG_FILE'])
    require(path.stat().st_mode & 0o077 == 0, 'Release test configuration must be private')
    value = json.loads(path.read_bytes())
    url = urllib.parse.urlsplit(value['manager_url'])
    require(url.scheme == 'https' and url.hostname and not url.username
            and not url.password and not url.query and not url.fragment
            and url.path in ('', '/'), 'Manager must be an HTTPS origin')
    require(value.get('protected_tenant_ids') and len(set(value['protected_tenant_ids']))
            == len(value['protected_tenant_ids']), 'Protected stable identities required')
    for tenant in value['protected_tenant_ids']:
        require(re.fullmatch(r'[a-z][a-z0-9-]{0,62}', tenant), 'Invalid protected identity')
    require(set(value['identities']) == {'preview', 'early-1', 'early-2'},
            'Three isolated test identities required')
    subjects = [item['owner']['subject'] for item in value['identities'].values()]
    require(len(set(subjects)) == 3, 'Test identities must be isolated')
    return value


class Manager:
    def __init__(self, config):
        self.url = config['manager_url'].rstrip('/')
        self.invoker = config.get('manager_invoker_service_account')
        self.route = release_test_manager.Route(config)

    def call(self, method, path, body=None, missing=False, deadline=None):
        # Select the destination before minting its audience-bound token.
        url, invoker = self.route.select(method, path, body)
        # Tokens remain in memory, never command arguments or release evidence.
        command = ['gcloud', 'auth', 'print-identity-token']
        if invoker:
            command += ['--impersonate-service-account=' + invoker, '--audiences=' + url]
        elif os.environ.get('GITHUB_ACTIONS') == 'true':
            command += ['--audiences=' + url]
        token = subprocess.check_output(command, text=True, stderr=subprocess.DEVNULL).strip()
        request = urllib.request.Request(url + path, method=method,
            headers={'Authorization': 'Bearer ' + token, 'Content-Type': 'application/json'},
            data=None if body is None else json.dumps(body).encode())
        def send():
            remaining = 140 if deadline is None else deadline - time.time()
            if remaining <= 0:
                raise ManagerDeadlineExpired('Tenant manager provisioning deadline expired')
            try:
                with urllib.request.urlopen(request, timeout=min(140, remaining)) as response:
                    status, raw = response.status, response.read(2 * 1024**2)
            except urllib.error.HTTPError as error:
                if missing and error.code == 404:
                    error.close()
                    return None
                locked, code, condition = False, None, None
                if error.code in (409, 423):
                    try:
                        raw_error = error.read(65537)
                        payload = json.loads(raw_error) if len(raw_error) <= 65536 else None
                        detail = payload.get('error') if isinstance(payload, dict) else None
                        if isinstance(payload, dict) and payload.get('success') is False and isinstance(detail, dict):
                            if isinstance(detail.get('code'), str) and re.fullmatch(r'[a-z][a-z0-9_]{0,63}', detail['code']):
                                code = detail['code']
                            locked = (error.code == 423 and code == 'mutation_locked' and detail.get('retryable') is True)
                            if (error.code == 409 and method == 'GET' and path.endswith('/runtime')
                                    and 'data' in payload and payload['data'] is None
                                    and code == 'conflict' and detail.get('retryable') is False
                                    and detail.get('message') == 'selected workload image or readiness does not match'):
                                condition = 'runtime_readiness_pending'
                    except (ValueError, UnicodeError):
                        pass
                error.close()
                # Do not echo service bodies or credentials into job logs.
                if error.code == 429 and method == 'GET':
                    raise ManagerReadThrottled(error.code, method) from None
                if locked:
                    raise ManagerMutationLocked(error.code, method) from None
                raise ManagerError(error.code, method, code=code, condition=condition) from None
            except urllib.error.URLError as error:
                if not isinstance(error.reason, (TimeoutError, ConnectionError)):
                    raise
                raise ManagerTransportUncertain(method) from None
            except (TimeoutError, ConnectionError, http.client.IncompleteRead):
                raise ManagerTransportUncertain(method) from None
            value = json.loads(raw)
            require(status in (200, 202) and value.get('success') is True,
                    'Tenant manager did not confirm operation')
            self.route.observe(path, value['data'])
            return value['data']
        return retry_busy((ManagerMutationLocked, ManagerReadThrottled), send)


class ManagerError(RuntimeError):
    def __init__(self, status, method, *, code=None, condition=None):
        self.status = status
        self.code = code
        self.condition = condition
        super().__init__(f'Tenant manager {method} failed with HTTP {status}')


class ManagerReadThrottled(ManagerError):
    """A rate-limited read can resume within the existing bounded wait."""


class ManagerMutationLocked(ManagerError):
    """The manager confirmed that its mutation fence was busy before effects."""


class ManagerTransportUncertain(RuntimeError):
    """Transport ended without confirming whether the manager committed effects."""

    def __init__(self, method):
        super().__init__(f'Tenant manager {method} transport ended without confirmation')


class ManagerDeadlineExpired(RuntimeError):
    """No further request may start after the owning provisioning deadline."""


def stable_selection(manager, config):
    result = {}
    for tenant in config['protected_tenant_ids']:
        standalone = config.get('protected_standalone', {}).get(tenant)
        if standalone:
            observed = protected_report(standalone)
            require(observed.get('tenant_id') == tenant
                    and observed.get('installed_track') == 'general-release'
                    and re.fullmatch(r'[a-f0-9]{64}', observed.get('manifest_digest', ''))
                    and re.fullmatch(r'[a-f0-9]{64}', observed.get('descriptor_sha256', ''))
                    and isinstance(observed.get('artifact_digests'), dict) and observed['artifact_digests']
                    and all(isinstance(value, str) and re.fullmatch(r'[a-f0-9]{64}', value) for value in observed['artifact_digests'].values())
                    and isinstance(observed.get('feature_flags'), dict)
                    and all(type(value) is bool for value in observed['feature_flags'].values()),
                    'Protected collector is not a verified General installation')
            result[tenant] = {name: observed[name] for name in ('tenant_id', 'installation_id', 'instance_id',
                'installed_track', 'manifest_digest', 'descriptor_sha256', 'artifact_digests', 'feature_flags')}
            result[tenant]['general_release_only'] = observed.get('general_release_only')
            continue
        view = manager.call('GET', '/v1/tenants/' + tenant + '/runtime')
        observed = view.get('observed') or {}
        require(view['track'] == 'general-release'
                and observed.get('installed_track') == 'general-release'
                and re.fullmatch(r'[a-f0-9]{64}', observed.get('manifest_digest', '')),
                'Protected stable installation is not verified on general release')
        result[tenant] = observed['manifest_digest']
    return result



def protected_report(config):
    uri = config['report_uri']
    require(re.fullmatch(r'gs://[a-z0-9._-]+/runtime-status/[a-z0-9-]+/current.json', uri),
            'Protected report must be an existing runtime collector object')
    project = config['project']
    metadata = json.loads(subprocess.check_output(['gcloud', 'storage', 'objects', 'describe', uri,
        '--project=' + project, '--raw', '--format=json'], text=True))
    updated = datetime.datetime.fromisoformat(metadata['updated'].replace('Z', '+00:00')).timestamp()
    require(0 <= time.time() - updated <= 90 and 0 < int(metadata['size']) <= 2 * 1024**2,
            'Protected runtime report is stale or oversized')
    raw = subprocess.check_output(['gcloud', 'storage', 'cat', uri + '#' + str(metadata['generation']),
        '--project=' + project])
    require(len(raw) == int(metadata['size']), 'Protected runtime report size changed')
    value = json.loads(raw)
    require(value.get('schema_version') == 1 and value.get('instance_id') == config['instance_id']
            and value.get('installation_id') == config['installation_id']
            and value.get('quiesced') is False and value.get('health')
            and all(healthy is True for healthy in value['health'].values()),
            'Protected runtime collector identity or health differs')
    return value


def expected_report(view, track, digest, entry):
    observed = view.get('observed') or {}
    target = observed.get('target')
    if target not in entry['targets']:
        return False
    versions = {name: entry['components'][name]['version']
                for name in entry['targets'][target]['components']}
    return (view['track'] == track and observed.get('installed_track') == track
            and observed.get('manifest_digest') == digest and observed.get('status') == 'ready'
            and observed.get('artifacts') == versions
            and observed.get('feature_flags') == entry['feature_flags']
            and view.get('observed_at', 0) >= time.time() - 90)


def wait_ready(manager, tenant, track, digest, entry, deadline):
    while time.time() < deadline:
        try:
            view = manager.call('GET', '/v1/tenants/' + tenant + '/runtime', deadline=deadline)
        except ManagerDeadlineExpired:
            break
        except ManagerError as error:
            # A pending apply can temporarily expose mixed old/new workloads.
            # Retry only this observed read condition; do not retry mutations or other conflicts.
            if not (error.status == 409 and error.code == 'conflict'
                    and error.condition == 'runtime_readiness_pending'):
                raise
        else:
            if expected_report(view, track, digest, entry):
                return view['observed']
        time.sleep(min(10, max(0, deadline - time.time())))
    raise RuntimeError('Enrolled tenant did not install the exact candidate before its deadline')


def provision(manager, tenant, request, deadline):
    path = '/v1/tenants/' + tenant
    while time.time() < deadline:
        try:
            current = manager.call('GET', path, missing=True, deadline=deadline)
        except ManagerDeadlineExpired:
            break
        except ManagerTransportUncertain:
            # Never repeat a write until the same tenant can be reconciled.
            time.sleep(min(10, max(0, deadline - time.time())))
            continue
        if current and current['state'] == 'ready':
            return current
        require(not current or current['state'] not in ('deleting', 'deleted'),
                'Release-owned tenant is already being deleted')
        if time.time() >= deadline:
            break
        try:
            current = manager.call('PUT', path, request, deadline=deadline)
        except ManagerDeadlineExpired:
            break
        except (ManagerTransportUncertain, ManagerMutationLocked):
            current = None
        except ManagerError as error:
            if error.status not in (429, 503, 504):
                raise
            current = None
        if current and current['state'] == 'ready':
            return current
        time.sleep(min(10, max(0, deadline - time.time())))
    raise RuntimeError('Release-owned tenant provisioning did not complete')


def write_private(path, value):
    with open(path, 'w', opener=lambda name, flags: os.open(name, flags, 0o600)) as output:
        json.dump(value, output, sort_keys=True)


def immutable_json(storage, rollout, directory, prefix, value):
    data = rollout.tracks.encoded(value)
    digest = hashlib.sha256(data).hexdigest()
    path = directory / (digest + '.json')
    path.write_bytes(data)
    uri = prefix + '/' + digest + '.json'
    storage.immutable(path, uri)
    return {'uri': uri, 'sha256': digest}


def cohort_preview_prefix(release_id, value='pv'):
    require(value == 'pv' or isinstance(release_id, str) and re.fullmatch(r'[a-f0-9]{64}', release_id)
            and value == 'pv-r' + release_id[:12], 'Preview prefix must identify the enrolled release cohort')
    return value


def cohort_workflow(record, config):
    """Keep prepared ownership separate from the workflow executing this attempt."""
    workflow = ((record.get('production_test') or {}).get('workflow_run_id')
                or (config.get('release_cohort') or {}).get('workflow_run_id')
                or os.environ.get('GITHUB_RUN_ID'))
    require(re.fullmatch(r'[1-9][0-9]*', str(workflow)) is not None,
            'Release cohort workflow identity is required')
    return int(workflow)


def cohort_cleanup_descriptor(record, config):
    preview_prefix = cohort_preview_prefix(record.get('digest'), config.get('preview_host_prefix', 'pv'))
    descriptor = config.get('release_cohort')
    require((preview_prefix == 'pv') == (descriptor is None), 'Isolated preview prefix requires its cleanup descriptor')
    if descriptor is None:
        return None
    workflow = cohort_workflow(record, config)
    fields = {'schema_version', 'release_id', 'workflow_run_id', 'expires_at', 'systems', 'sandboxes', 'resources'}
    require(isinstance(descriptor, dict) and fields <= set(descriptor) <= fields | {'dns', 'network_resources'} and descriptor['schema_version'] == 1
            and descriptor['release_id'] == record['digest']
            and workflow is not None and str(descriptor['workflow_run_id']) == str(workflow)
            and type(descriptor['expires_at']) is int
            and isinstance(descriptor['resources'], list) and 0 < len(descriptor['resources']) <= 32,
            'Cohort cleanup descriptor differs from the enrolled release')
    require(all(isinstance(descriptor[name], dict) and set(descriptor[name]) == {'project_id', 'location', 'cluster'}
                for name in ('systems', 'sandboxes')), 'Invalid cohort cleanup cluster descriptor')
    require(all(isinstance(row, dict) and set(row) == {'cluster', 'kind', 'name', 'namespace', 'uid'}
                and row['cluster'] in ('systems', 'sandboxes')
                and (row['kind'] in ('Namespace', 'ClusterRole', 'ClusterRoleBinding')
                     or row['kind'] in ('ValidatingAdmissionPolicy', 'ValidatingAdmissionPolicyBinding')
                     and row['cluster'] == 'sandboxes' and row['namespace'] is None
                     and row['name'] == 'tenant-standard-runtime-' + record['digest'][:12])
                for row in descriptor['resources']), 'Invalid cohort cleanup resource descriptor')
    if 'network_resources' in descriptor:
        validate_network_cleanup_resources(descriptor['network_resources'], record['digest'])
    if 'dns' in descriptor:
        dns = descriptor['dns']
        require(isinstance(dns, dict) and set(dns) == {'project_id', 'zone', 'owner', 'records'}
                and dns['project_id'] == 'oss-tenant-network' and dns['zone'] == 'platform-internal'
                and dns['owner'] == {'release_id': record['digest'], 'workflow_run_id': str(workflow)}
                and isinstance(dns['records'], list) and len(dns['records']) == 3,
                'Invalid cohort DNS ownership')
        names, addresses = set(), set()
        expected = {prefix + '-r' + record['digest'][:12] + '.internal.tryhamster.dev.'
                    for prefix in ('sandbox-access', 'sandbox-preview', 'openshell')}
        for row in dns['records']:
            require(isinstance(row, dict) and set(row) == {'name', 'address'}
                    and row['name'] in expected and row['name'] not in names,
                    'DNS record escapes this cohort')
            address = ipaddress.ip_address(row['address'])
            require(address.version == 4 and address.is_private
                    and str(address) not in ('10.128.0.2', '10.144.0.2'),
                    'Cohort DNS requires an isolated private address')
            names.add(row['name'])
            addresses.add(address)
        require(len(addresses) == 3, 'Cohort DNS addresses must be distinct')
    return descriptor



def validate_network_cleanup_resources(rows, release_id):
    """Bound shared-namespace cleanup to this cohort's exact network objects."""
    short = release_id[:12]
    suffix = hashlib.sha256(('release-' + short + '-gateway').encode()).hexdigest()[:12]
    publisher = 'inventory-' + suffix
    allowed = {('ConfigMap', 'openshell-network', 'inventory-' + short + '-current')}
    allowed.update((kind, 'openshell-network', publisher) for kind in
                   ('ServiceAccount', 'ConfigMap', 'PersistentVolumeClaim', 'Deployment',
                    'NetworkPolicy', 'Role', 'RoleBinding'))
    allowed.update((kind, 'openshell-network', 'kata-controller-' + suffix)
                   for kind in ('Role', 'RoleBinding'))
    allowed.update((kind, 'kata-system', 'kata-guard-reader-' + suffix)
                   for kind in ('Role', 'RoleBinding'))
    allowed.update((kind, None, publisher) for kind in ('ClusterRole', 'ClusterRoleBinding'))
    allowed.update((kind, None, 'kata-inventory-' + suffix)
                   for kind in ('ValidatingAdmissionPolicy', 'ValidatingAdmissionPolicyBinding'))
    require(isinstance(rows, list) and 0 < len(rows) <= 16,
            'Invalid cohort network cleanup resources')
    seen, uids = set(), set()
    for row in rows:
        require(isinstance(row, dict) and set(row) == {'cluster', 'kind', 'name', 'namespace', 'uid'}
                and all(isinstance(row[key], str) for key in ('cluster', 'kind', 'name', 'uid'))
                and (row['namespace'] is None or isinstance(row['namespace'], str)),
                'Invalid cohort network cleanup resource')
        key = (row['kind'], row['namespace'], row['name'])
        require(row['cluster'] == 'sandboxes' and key in allowed and key not in seen
                and re.fullmatch(r'[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}', row['uid'])
                and row['uid'] not in uids, 'Network cleanup resource escapes this cohort')
        seen.add(key)
        uids.add(row['uid'])


def cohort_command(action, payload, record, rollout, storage, directory, timeout=300):
    require(action in ('cleanup', 'enroll-preview') and timeout > 0, 'Invalid cohort operation')
    path = directory / ('release-cohort-' + action + '-config.json')
    write_private(path, payload)
    config_sha256 = hashlib.sha256(path.read_bytes()).hexdigest()
    tool = Path(rollout.__file__).resolve().parents[1] / 'sandbox-runtime/release_cohort.py'
    try:
        result = subprocess.run([sys.executable, str(tool), action, '--config', str(path)],
                                capture_output=True, text=True, timeout=timeout)
        execution = {'returncode': result.returncode, 'stdout': result.stdout, 'stderr': result.stderr}
    except subprocess.TimeoutExpired as error:
        text = lambda value: value.decode('utf-8', 'replace') if isinstance(value, bytes) else value or ''
        execution = {'returncode': None, 'stdout': text(error.stdout), 'stderr': text(error.stderr), 'timed_out': True}
    execution.update(action=action, release_id=record['digest'],
                     config_sha256=config_sha256)
    require(len(execution['stdout']) <= 65536 and len(execution['stderr']) <= 65536, 'Oversized cohort command diagnostics')
    write_private(directory / ('cohort-' + action + '-command.json'), execution)
    evidence = immutable_json(storage, rollout, directory,
        rollout.PREFIX + '/releases/tracks/' + record['digest'] + '/cohort-' + action,
        execution)
    require(execution['returncode'] == 0, 'Release-owned cohort ' + action + ' failed')
    return {'receipt': json.loads(execution['stdout']), 'evidence': evidence}


def cleanup_cohort(descriptor, record, rollout, storage, directory):
    if descriptor is None:
        return None
    result = cohort_command('cleanup', descriptor, record, rollout, storage, directory)
    receipt = result['receipt']
    require(isinstance(receipt, dict) and receipt.get('cleaned') is True
            and receipt.get('release_id') == record['digest']
            and str(receipt.get('workflow_run_id')) == str(record['production_test']['workflow_run_id']),
            'Cohort cleanup did not verify the enrolled release')
    return result


def cohort_enrollment_descriptor(record, config):
    descriptor = cohort_cleanup_descriptor(record, config)
    if descriptor is None:
        return None
    services = config.get('release_test_services')
    require(isinstance(services, dict) and services.get('release_id') == descriptor['release_id']
            and str(services.get('workflow_run_id')) == str(descriptor['workflow_run_id'])
            and services.get('expires_at') == descriptor['expires_at']
            and services.get('preview_host_prefix') == config['preview_host_prefix']
            and time.time() < descriptor['expires_at'], 'Cohort service descriptor differs or has expired')
    return {'cohort': descriptor, 'services': services}


def refresh_cohort_preview(record, config, contexts, rollout, storage, directory):
    descriptor = cohort_enrollment_descriptor(record, config)
    if descriptor is None:
        return None
    stages = {context['stage'] for context, _ in contexts}
    require(len(stages) == 1, 'Preview refresh requires one enrolled stage')
    timeout = min(300, descriptor['cohort']['expires_at'] - time.time(),
                  stage_expires_at(record, next(iter(stages))) - time.time())
    result = cohort_command('enroll-preview', descriptor, record, rollout, storage, directory, timeout)
    tenants = result['receipt'].get('tenants') if isinstance(result['receipt'], dict) else None
    expected = {context['identity']['tenant_id'] for context, _ in contexts}
    enrolled = {tenant['tenant_id'] for stage in record['production_test']['stages'].values() for tenant in stage['tenants']}
    require(isinstance(tenants, list) and all(isinstance(tenant, str) for tenant in tenants)
            and expected and len(tenants) == len(set(tenants)) and expected <= set(tenants) <= enrolled,
            'Cohort Preview has not enrolled the expected tenants')
    return result


def browser_input(directory, context, state):
    identity = context['identity']
    target = identity['target']
    entry = context['entry']
    credentials = directory / (identity['tenant_id'] + '-identity.json')
    write_private(credentials, context['user'])
    result = dict(schema_version=1, producer=PRODUCER, workflow_run_id=context['workflow_run_id'],
        release_id=context['release_id'], stage=context['stage'], manifest_digest=context['digest'],
        preview_host_prefix=cohort_preview_prefix(context['release_id'], context.get('preview_host_prefix', 'pv')),
        **{name: identity[name] for name in ('tenant_id', 'installation_id', 'instance_id', 'target', 'public_url')},
        artifacts={name: entry['components'][name]['version'] for name in entry['targets'][target]['components']},
        artifact_digests={name: entry['components'][name]['artifacts'][target]['sha256']
                          for name in entry['targets'][target]['components']},
        feature_flags=entry['feature_flags'], identity_file=str(credentials.resolve()),
        state_file=str(state.resolve()), preview=context['fixture'],
        initial_track=context.get('initial_track'), initial_manifest_digest=context.get('initial_manifest_digest'))
    if context.get('dependency_preparation'):
        result['dependency_preparation'] = context['dependency_preparation']
    if context.get('model_connection'):
        result['model_connection'] = context['model_connection']
    if context.get('purpose'):
        result['purpose'] = context['purpose']
    return result


def browser(directory, context, mode, state, capture=None):
    output = directory / (context['identity']['tenant_id'] + '-' + mode)
    path = directory / (context['identity']['tenant_id'] + '-browser-context.json')
    value = browser_input(directory, context, state)
    value['evidence_uri'] = context.get('evidence_uri', '')
    if context.get('peer'):
        value['peer'] = context['peer']
    write_private(path, value)
    try:
        subprocess.run(['node', 'scripts/release-public-smoke.mjs', mode, str(path), str(output)], check=True)
    except subprocess.CalledProcessError:
        if capture is not None:
            evidence = {'tenant_id': context['identity']['tenant_id'], 'mode': mode, 'manifest_digest': context['digest']}
            for name, source in (('browser', output / 'browser-evidence.json'), ('partial_seed', state)):
                if source.is_file():
                    require(not source.is_symlink() and source.stat().st_size <= 1024 * 1024, 'Invalid failed browser evidence')
                    evidence[name] = json.loads(source.read_bytes())
            print(json.dumps({'status': 'failed-public-browser', 'evidence': capture(evidence)}))
        raise
    if mode == 'seed':
        return json.loads(state.read_bytes())
    if mode == 'prepare-model':
        return json.loads((output / 'model-connection.json').read_bytes())
    return json.loads((output / 'browser-receipt.json').read_bytes()), output / 'browser-evidence.json'


def prepare_fixture(directory, context, state, expires, native_release_id=None):
    seed = json.loads(state.read_bytes())
    saved = seed.get('preview')
    if saved and context['identity']['target'] != 'kubernetes-linux-x86_64':
        return saved
    fixture = release_fixture_transport.prepare(dict(context, seed=seed), directory, int(expires),
        native_release_id=native_release_id, ssh_key_file=context.get('ssh_key_file'))
    seed = dict(seed, preview=fixture)
    write_private(state, seed)
    return fixture


def tenant_id(digest, role):
    return 'rt-' + digest[:12] + '-' + {'preview': 'p', 'early-1': 'e1', 'early-2': 'e2'}[role]


def operation_id(digest, workflow, tenant):
    return str(uuid.UUID(bytes=hashlib.sha256(f'{digest}:{workflow}:{tenant}:provision'.encode()).digest()[:16]))


def unexpected_journal(row):
    try:
        priority = int(row.get('PRIORITY', '6'))
    except (ValueError, TypeError):
        return True
    message = row.get('MESSAGE', '')
    return priority <= 3 or isinstance(message, str) and any(marker in message for marker in (
        'Main process exited', 'Failed with result', 'Scheduled restart job',
        'Out of memory', 'Killed process', 'Dumped core'))


def cloud_run_evidence(dependency, release_id, started_at, ended_at):
    require(set(dependency) == {'project_id', 'region', 'service', 'image', 'revision'},
            'Invalid Cloud Run dependency descriptor')
    project, region, service, image, revision = (dependency[key] for key in
        ('project_id', 'region', 'service', 'image', 'revision'))
    require(re.fullmatch(r'[a-z][a-z0-9-]{4,28}[a-z0-9]', project)
            and re.fullmatch(r'[a-z][a-z0-9-]{1,40}', region)
            and re.fullmatch('release-' + re.escape(release_id[:12]) + r'-[a-z0-9-]{1,40}', service)
            and re.fullmatch(re.escape(service) + r'-[a-z0-9-]+', revision)
            and re.fullmatch(r'[A-Za-z0-9._:/-]+@sha256:[0-9a-f]{64}', image),
            'Cloud Run dependency must name the pinned release-owned service')
    instant = lambda value: datetime.datetime.fromtimestamp(value, datetime.timezone.utc).isoformat().replace('+00:00', 'Z')
    labels = {'project_id': project, 'location': region, 'service_name': service}
    lifecycle = r'(?i)starting new instance|container.*(terminated|crash)|memory limit exceeded|failed to start'
    query = ' AND '.join(['resource.type="cloud_run_revision"',
        *['resource.labels.' + key + '=' + json.dumps(value) for key, value in labels.items()],
        'timestamp>=' + json.dumps(instant(started_at)), 'timestamp<=' + json.dumps(instant(ended_at)),
        '(' + release_fixture_kubernetes.cloud_failure_filter() + ' OR textPayload =~ ' + json.dumps(lifecycle) + ')'])
    result = {'cloud_run_dependency': dependency, 'filter': query, 'logs': [], 'restarts': []}
    try:
        raw_service = subprocess.check_output(['gcloud', 'run', 'services', 'describe', service,
            '--project=' + project, '--region=' + region, '--format=json'], stderr=subprocess.PIPE, timeout=90)
        require(len(raw_service) <= 1024 * 1024, 'Cloud Run service metadata exceeds bound')
        actual = json.loads(raw_service)
        status = actual.get('status', {})
        require(any(row.get('type') == 'Ready' and row.get('status') == 'True' for row in status.get('conditions', []))
                and status.get('latestReadyRevisionName') == revision
                and actual['spec']['template']['spec']['containers'][0]['image'] == image
                and sum(row.get('percent', 0) for row in status.get('traffic', []) if row.get('revisionName') == revision) == 100,
                'Cloud Run dependency revision, image or readiness changed')
        result['verified_revision'] = revision
        raw = subprocess.check_output(['gcloud', 'logging', 'read', query,
            '--project=' + project, '--format=json', '--limit=201'], stderr=subprocess.PIPE, timeout=90)
        require(len(raw) <= 4 * 1024 * 1024, 'Cloud Run log evidence exceeds bound')
        result['raw_logs'] = raw.decode()
        rows = json.loads(raw)
        require(isinstance(rows, list) and len(rows) < 201, 'Cloud Run log evidence was truncated')
        for row in rows:
            resource = row.get('resource', {})
            require(resource.get('type') == 'cloud_run_revision'
                    and all(resource.get('labels', {}).get(key) == value for key, value in labels.items())
                    and resource.get('labels', {}).get('revision_name') == revision
                    and started_at <= release_fixture_kubernetes.timestamp(row['timestamp']) <= ended_at,
                    'Cloud Run log escaped the pinned dependency or interval')
        result['logs'] = rows
        result['raw_logs'] = raw.decode()
    except (subprocess.SubprocessError, OSError, ValueError, KeyError, TypeError) as error:
        result['logs'].append({'error': 'cloud_run_dependency_verification_failed', 'kind': type(error).__name__})
    return result


def cloud_evidence(config, contexts, started_at, directory, storage, rollout, prefix, cohort_baseline=None):
    evidence = []
    for context, _ in contexts:
        identity = context['identity']
        if identity['target'] == 'kubernetes-linux-x86_64':
            evidence.append(release_fixture_transport.collect(context, started_at, int(time.time()), directory))
            continue
        scope = 'resource.type="gce_instance" AND resource.labels.instance_id="' + identity['instance_id'] + '"'
        query = f'({scope}) AND timestamp >= "{time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(started_at))}" AND (severity>=ERROR OR protoPayload.methodName="v1.compute.instances.reset")'
        raw = subprocess.check_output(['gcloud', 'logging', 'read', query,
            '--project=' + context['project_id'], '--format=json', '--limit=1000'], text=True)
        logs = json.loads(raw)
        require(len(logs) < 1000, 'Candidate cloud log query was truncated')
        guest_dir = directory / (identity['tenant_id'] + '-journal')
        guest_dir.mkdir(exist_ok=True, mode=0o700)
        guest = release_fixture_transport.Guest(context, guest_dir, config.get('test_ssh_key_file'))
        try:
            journal = guest.ssh('sudo -n journalctl --since=@' + str(int(started_at))
                                + ' --until=@' + str(int(time.time())) + ' --no-pager --output=json', 90)
            rows = [json.loads(line) for line in journal.splitlines() if line.strip()]
        finally:
            if not config.get('test_ssh_key_file'):
                for name in ('operator-ssh', 'operator-ssh.pub'):
                    (guest_dir / name).unlink(missing_ok=True)
        failures = [row for row in rows if unexpected_journal(row)]
        evidence.append({'tenant_id': identity['tenant_id'], 'filter': query,
                         'logs': logs, 'journal': rows, 'unexpected_journal': failures})
    if cohort_baseline is not None:
        evidence.extend(release_fixture_kubernetes.collect_cohort(config['release_cohort'],
            config['dependency_images'], cohort_baseline, started_at, int(time.time()), directory))
    dependencies = config.get('cloud_run_dependencies', [])
    require(isinstance(dependencies, list) and len(dependencies) <= 4, 'Invalid Cloud Run dependency enrollment')
    if dependencies:
        release_ids = {context['release_id'] for context, _ in contexts}
        require(len(release_ids) == 1, 'Cloud Run dependencies require one release cohort')
        evidence.extend(cloud_run_evidence(dependency, next(iter(release_ids)), started_at, int(time.time()))
                        for dependency in dependencies)
    pointer = immutable_json(storage, rollout, directory, prefix + '/cloud-logs', evidence)
    require(all(not item['logs'] and not item.get('unexpected_journal', []) and not item.get('restarts', []) for item in evidence),
            'Unexpected candidate cloud/journal errors or restarts')
    return pointer


def workflow_execution():
    """Bind this attempt separately from the durable enrollment's owning run."""
    run_id = os.environ.get('GITHUB_RUN_ID', '')
    attempt = os.environ.get('GITHUB_RUN_ATTEMPT', '')
    commit = os.environ.get('GITHUB_SHA', '')
    require(os.environ.get('GITHUB_WORKFLOW_REF') == PRODUCER
            and re.fullmatch(r'[1-9][0-9]*', run_id)
            and re.fullmatch(r'[1-9][0-9]*', attempt)
            and re.fullmatch(r'[a-f0-9]{40}', commit), 'Verified workflow execution is required')
    return {'run_id': int(run_id), 'run_attempt': int(attempt), 'source_commit': commit,
            'url': 'https://github.com/gethamster/oss-system/actions/runs/' + run_id}


def signed_smoke(reports, contexts, record, stage, workflow, directory, prefix, rollout, storage, key, extra=None):
    receipt = {'schema_version': 1, 'producer': PRODUCER, 'workflow_run_id': workflow,
        'entry_digest': (record['baseline_repair']['entry_digest'] if stage == 'general-release' else
                         record['source_digest'] if stage == 'developer-preview' else record['digest']), 'stage': stage,
        'started_at': min(report['started_at'] for report in reports),
        'finished_at': max(report['finished_at'] for report in reports),
        'observation_seconds': min(report['observation_seconds'] for report in reports),
        'tenants': [{'identity': context['identity'], 'artifacts': report['artifacts'],
                     'feature_flags': report['feature_flags'], 'checks': report['checks'],
                     'errors': report['errors']} for (context, _), report in zip(contexts, reports)],
        'evidence': immutable_json(storage, rollout, directory, prefix + '/evidence',
                                   {'reports': reports, 'cloud': extra, 'workflow_execution': workflow_execution()})}
    path = directory / ('public-smoke-' + str(receipt['finished_at']) + '.json')
    signed = path.with_suffix('.signed.json')
    path.write_bytes(rollout.tracks.encoded(receipt))
    rollout.release.sign(path, key, signed, validator=rollout.track_tests.validate_receipt)
    return retry_mutation(rollout, rollout.public_smoke, record['digest'], signed, key, storage)


def preparation_controller(config, contexts, directory):
    """Prepare a controller limited to this stage's exact tenant namespaces.

    It is launched only after every browser has recorded its cold proof. The
    private runtime config contains operator-owned artifact pins, never fixture
    commands or tenant credentials. Tenant service discovers its own secret.
    """
    preparation = config.get('dependency_preparation')
    if preparation is None:
        require('dependency-preparation' not in (config.get('dependency_images') or {}),
                'Candidate preparation image requires dependency qualification')
        return None
    require(isinstance(preparation, dict) and set(preparation) == {'fixtures', 'controller'},
            'Provide preparation fixtures and a pinned controller')
    controller = preparation['controller']
    require(isinstance(controller, dict) and set(controller) == {'script', 'sha256', 'config'},
            'Preparation controller requires an exact script digest and private config')
    script = Path(controller['script'])
    require(script.is_absolute() and script.is_file() and not script.is_symlink()
            and hashlib.sha256(script.read_bytes()).hexdigest() == controller['sha256'],
            'Preparation controller script pin differs')
    runtime = json.loads(Path(controller['config']).read_bytes())
    require(runtime.get('discover_tenants') is not True, 'Qualification cannot discover unrelated tenants')
    namespaces = []
    for context, _ in contexts:
        placement = context.get('placement') or {}
        namespace = placement.get('team_namespace')
        require(isinstance(namespace, str) and re.fullmatch(r'team-[a-z0-9-]{1,58}', namespace),
                'Preparation controller needs the provisioned tenant namespace')
        namespaces.append(namespace)
    require(len(set(namespaces)) == len(contexts), 'Duplicate preparation tenant placement')
    require(set(runtime.get('namespaces', [])) == set(namespaces),
            'Controller namespace allowlist must exactly match the enrolled stage')
    path = directory / 'dependency-preparation-controller.json'
    write_private(path, runtime)
    return [sys.executable, str(script), '--config', str(path), '--state', str(directory / 'preparation-controller-state')]


def cold_preparation_ready(processes, contexts):
    for (_, output), (context, _) in zip(processes, contexts):
        path = output / 'dependency-preparation-cold.json'
        if not path.is_file():
            return False
        marker = json.loads(path.read_bytes())
        require(marker.get('schema_version') == 1
                and marker.get('tenant_id') == context['identity']['tenant_id']
                and marker.get('release_id') == context['release_id']
                and marker.get('manifest_digest') == context['digest'], 'Cold dependency evidence owner changed')
        fixtures = marker.get('fixtures', [])
        require(len(fixtures) == 2 and all(item.get('cold', {}).get('validation_operation_id') for item in fixtures),
                'Cold dependency evidence is incomplete')
    return True


def qualify_cohort(contexts, record, stage, workflow, directory, prefix, rollout, storage, key, manager, config, cohort_preview=None):
    """Run both early browsers together while the existing collector accrues health."""
    processes = []
    preparation_process = None
    preparation_command = preparation_controller(config, contexts, directory) if stage != 'general-release' else None
    attempt = str(time.time_ns())
    cohort_baseline = None
    try:
        expires = stage_expires_at(record, stage)
        baseline_evidence = None
        if config.get('release_cohort') is not None:
            cohort_baseline = release_fixture_kubernetes.snapshot_cohort(
                cohort_cleanup_descriptor(record, config), config.get('dependency_images'), directory)
            baseline_evidence = immutable_json(storage, rollout, directory, prefix + '/cohort-baseline', cohort_baseline)
        for context, state in contexts:
            output = directory / (context['identity']['tenant_id'] + '-qualify-' + attempt)
            path = directory / (context['identity']['tenant_id'] + '-browser.json')
            value = browser_input(directory, context, state)
            value.update(evidence_uri=prefix + '/' + context['identity']['tenant_id'] + '/' + attempt + '/final.json',
                         initial_evidence_uri=prefix + '/' + context['identity']['tenant_id'] + '/' + attempt + '/initial.json',
                         observation_seconds=0 if stage == 'general-release' else
                                             record.get('early_seconds' if stage == 'early-release'
                                                        else 'required_seconds', 0))
            if context.get('peer'):
                value['peer'] = context['peer']
            write_private(path, value)
            process = subprocess.Popen(['node', 'scripts/release-public-smoke.mjs', 'qualify', str(path), str(output)],
                stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
            processes.append((process, output))
        pending = {process.stdout: output for process, output in processes}
        deadline = min(expires, time.time() + (7200 if preparation_command else 600))
        while pending and time.time() < deadline:
            if preparation_command and preparation_process is None and cold_preparation_ready(processes, contexts):
                preparation_process = subprocess.Popen(preparation_command, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
            if preparation_process is not None:
                require(preparation_process.poll() is None, 'Preparation controller stopped during qualification')
            readable, _, _ = select.select(list(pending), [], [], 5)
            for stream in readable:
                line = stream.readline()
                require(bool(line), 'Public browser failed before observation')
                message = json.loads(line)
                if message.get('status') == 'observing':
                    del pending[stream]
        require(not pending, 'Public browser checks did not reach observation')
        if stage != 'general-release':
            initial = []
            for process, output in processes:
                report = json.loads((output / 'initial-browser-receipt.json').read_bytes())
                storage.immutable(output / 'initial-browser-evidence.json', report['evidence']['uri'])
                manager.call('POST', '/v1/runtime/tracks/canary', report)
                initial.append(report)
            record = signed_smoke(initial, contexts, record, stage, workflow, directory, prefix, rollout, storage, key,
                                  {'cohort_baseline': baseline_evidence} if baseline_evidence else None)
        stable = None if stage == 'general-release' else stable_selection(manager, config)
        next_scan = 0
        while any(process.poll() is None for process, _ in processes):
            require(time.time() < expires, 'Release test deadline expired')
            if time.time() >= next_scan:
                record = retry_mutation(rollout, rollout.observe, record['digest'], storage)
                if stable is not None:
                    require(stable_selection(manager, config) == stable, 'Protected stable selection changed')
                next_scan = time.time() + 45
            require(all(process.poll() in (None, 0) for process, _ in processes), 'Public browser observation failed')
            time.sleep(5)
        reports = []
        for process, output in processes:
            require(process.returncode == 0, 'Public browser observation failed')
            report = json.loads((output / 'browser-receipt.json').read_bytes())
            storage.immutable(output / 'browser-evidence.json', report['evidence']['uri'])
            manager.call('POST', '/v1/runtime/tracks/canary', report)
            reports.append(report)
        logs = cloud_evidence(config, contexts, min(report['started_at'] for report in reports),
                              directory, storage, rollout, prefix, cohort_baseline)
        if cohort_preview is not None:
            logs = {'runtime': logs, 'cohort_preview': cohort_preview}
        return signed_smoke(reports, contexts, record, stage, workflow, directory, prefix, rollout, storage, key, logs)
    except Exception as error:
        if cohort_baseline is not None:
            try:
                diagnostics = release_fixture_kubernetes.collect_cohort(config['release_cohort'],
                    config['dependency_images'], cohort_baseline, cohort_baseline['started_at'], int(time.time()), directory)
            except Exception as diagnostic_error:
                diagnostics = {'baseline': cohort_baseline, 'collection_error': str(diagnostic_error)}
            try:
                immutable_json(storage, rollout, directory, prefix + '/cohort-diagnostics', diagnostics)
            except Exception as preserve_error:
                error.add_note('Could not preserve cohort diagnostics: ' + str(preserve_error))
        raise
    finally:
        if preparation_process is not None and preparation_process.poll() is None:
            os.killpg(preparation_process.pid, signal.SIGTERM)
            try:
                preparation_process.wait(timeout=15)
            except subprocess.TimeoutExpired:
                os.killpg(preparation_process.pid, signal.SIGKILL)
                preparation_process.wait(timeout=5)
        for process, output in processes:
            if process.poll() is None:
                process.terminate()
                process.wait(timeout=15)
            # Preserve failed diagnostics too; they never count as a passing receipt.
            for path in output.glob('*evidence.json'):
                immutable_json(storage, rollout, directory, prefix + '/diagnostics', json.loads(path.read_bytes()))


def enrollment_request(record, stage, workflow, digest, expires):
    request = {'schema_version': 1, 'producer': PRODUCER, 'release_id': record['digest'],
               'workflow_run_id': str(workflow), 'stage': stage, 'candidate_digest': digest,
               'expires_at': int(expires)}
    if stage == 'general-release' or (stage == 'developer-preview' and 'baseline_repair' in record
                                     and record['baseline_repair'].get('tenant_only') is not True):
        request['purpose'] = 'baseline_repair'
    return request


def stage_expires_at(record, stage):
    production = record.get('production_test') or {}
    current = production.get('stages', {}).get(stage) or {}
    return current.get('expires_at', production.get('expires_at'))


def enroll_stage(record, stage, workflow, tenants, rollout, storage):
    production = record.get('production_test') or {}
    stages = production.get('stages', {})
    fresh_early = stage == 'early-release' and record.get('status') == 'promoted' and stage not in stages
    expires = stage_expires_at(record, stage)
    require(not production or fresh_early or type(expires) in (int, float) and time.time() < expires < float("inf"),
            'Release test ownership expired; cleanup required')
    updated = retry_mutation(rollout, rollout.update_tests, record['digest'],
                             {'stage': stage, 'workflow_run_id': workflow, 'tenants': tenants}, 'enroll', storage)
    require(stage in updated['production_test']['stages'], 'Release test stage was not enrolled')
    expires = stage_expires_at(updated, stage)
    require(type(expires) in (int, float) and time.time() < expires < float("inf"), 'Release test enrollment returned an expired lease')
    return updated, expires


def run_stage(record, stage, rollout, storage, key, directory, config, manager):
    tenant_baseline = record.get('baseline_repair', {}).get('tenant_only') is True
    baseline = stage == 'general-release' and 'baseline_repair' in record and not tenant_baseline
    require(baseline or stage in ('developer-preview', 'early-release'), 'Unsupported release test stage')
    require(set(record['source_entry']['targets']) == TARGETS
            and set(record['entry']['targets']) == TARGETS, 'Complete four-target candidate required')
    preview_host_prefix = cohort_preview_prefix(record['digest'], config.get('preview_host_prefix', 'pv'))
    cohort_enrollment_descriptor(record, config)
    before = None if baseline else stable_selection(manager, config)
    workflow = cohort_workflow(record, config)
    roles = ['early-1', 'early-2'] if stage == 'early-release' else ['preview']
    digest = (record['baseline_repair']['entry_digest'] if baseline else
              record['source_digest'] if stage == 'developer-preview' else record['digest'])
    entry = (record['baseline_repair']['entry'] if baseline else
             record['source_entry'] if stage == 'developer-preview' else record['entry'])
    prefix = rollout.PREFIX + '/releases/tracks/' + record['digest'] + '/' + stage
    live = storage.get(rollout.LIVE)
    require(live is not None, 'Published track manifest required')
    general = (record['baseline_repair']['entry'] if baseline or tenant_baseline and stage == 'developer-preview'
               else rollout.verify(live[0], key)['tracks']['general-release'])
    general_digest = rollout.tracks.digest(general)
    tenants = [{'tenant_id': tenant_id(record['digest'], role),
                'operation_id': operation_id(record['digest'], workflow, tenant_id(record['digest'], role)),
                'initial_track': 'early-release' if stage == 'early-release' else 'general-release'} for role in roles]
    record, expires = enroll_stage(record, stage, workflow, tenants, rollout, storage)
    for role in roles:
        identifier = tenant_id(record['digest'], role)
        require(identifier not in config['protected_tenant_ids'], 'Protected identity cannot be enrolled')
        request = enrollment_request(record, stage, workflow, digest, expires)
        enrollment = manager.call('PUT', '/v1/tenants/' + identifier + '/release-test', request)
        require(enrollment['operation_id'] == operation_id(record['digest'], workflow, identifier),
                'Enrolled operation differs from deterministic lifecycle operation')
    contexts = []
    for role, identity in zip(roles, tenants):
        path = '/v1/tenants/' + identity['tenant_id']
        credentials = config['identities'][role]
        create = {'display_name': 'Release qualification ' + role, 'identity_owner': credentials['owner'],
                  'initial_track': identity['initial_track'],
                  'initial_candidate_digest': digest if stage == 'early-release' else general_digest}
        provisioned = provision(manager, identity['tenant_id'], create, min(expires, time.time() + 1200))
        enrollment = manager.call('GET', path + '/release-test')
        require(enrollment['operation_id'] == identity['operation_id'], 'Tenant operation changed')
        origin = enrollment['public_url']
        context = {'origin': origin, 'user': credentials['user'], 'identity': identity,
                   'entry': entry, 'digest': digest, 'workflow_run_id': str(workflow),
                   'release_id': record['digest'], 'stage': stage,
                   'preview_host_prefix': preview_host_prefix,
                   'fixture': credentials.get('fixture', {}), 'role': role, 'project_id': provisioned['project_id'],
                   'ssh_key_file': config.get('test_ssh_key_file'),
                   'placement': provisioned.get('placement'),
                   'kubernetes': config.get('kubernetes')}
        if config.get('dependency_preparation') and not baseline:
            context['dependency_preparation'] = config['dependency_preparation']['fixtures']
        if config.get('release_cohort') is not None:
            context['release_cohort'] = cohort_cleanup_descriptor(record, config)
        if baseline:
            context['purpose'] = 'baseline_repair'
        state = directory / (identity['tenant_id'] + '-state.json')
        state_uri = prefix + '/' + identity['tenant_id'] + '-seed.json'
        saved = storage.get(state_uri)
        if not saved and stage == 'developer-preview' and 'baseline_repair' in record and not tenant_baseline:
            saved = storage.get(rollout.PREFIX + '/releases/tracks/' + record['digest']
                                + '/general-release/' + identity['tenant_id'] + '-seed.json')
        if saved:
            write_private(state, json.loads(saved[0]))
        if stage == 'developer-preview':
            view = manager.call('GET', path + '/runtime')
            if view['track'] == 'general-release':
                initial = wait_ready(manager, identity['tenant_id'], 'general-release', general_digest,
                                     general, min(expires, time.time() + 1200))
                view = manager.call('GET', path + '/runtime')
                if not saved:
                    context['identity'] = dict(identity, **{name: initial[name]
                        for name in ('installation_id', 'instance_id', 'target')}, public_url=origin)
                    context['initial_track'] = 'general-release'
                    context['initial_manifest_digest'] = initial['manifest_digest']
                    initial_context = dict(context, entry=general, digest=general_digest, stage='general-release', purpose='baseline_repair')
                    browser(directory, initial_context, 'seed', state,
                            lambda evidence: immutable_json(storage, rollout, directory, prefix + '/seed-diagnostics', evidence))
                    storage.immutable(state, state_uri)
                manager.call('PUT', path + '/runtime', {'expected_generation': view['desired']['generation'],
                             'track': stage, 'candidate_digest': digest})
            else:
                require(saved is not None, 'Upgraded preview tenant has no durable general-release seed')
        observed = wait_ready(manager, identity['tenant_id'], stage, digest, entry,
                              min(expires, time.time() + 1200))
        context['identity'] = dict(identity, installation_id=observed['installation_id'],
            instance_id=observed['instance_id'], target=observed['target'], public_url=origin)
        setup = config.get('tenant_setup')
        if setup is not None:
            enrollment = manager.call('GET', path + '/release-test')
            receipt = release_tenant_setup.prepare(context, setup, enrollment,
                config['protected_tenant_ids'], int(expires), directory,
                sre_root=Path(rollout.__file__).resolve().parents[1])
            write_private(directory / (identity['tenant_id'] + '-setup.json'), receipt)
            wait_ready(manager, identity['tenant_id'], stage, digest, entry, min(expires, time.time() + 300))
        if stage in ('early-release', 'general-release') and not saved:
            context['initial_track'], context['initial_manifest_digest'] = stage, digest
            browser(directory, context, 'seed', state,
                    lambda evidence: immutable_json(storage, rollout, directory, prefix + '/seed-diagnostics', evidence))
            storage.immutable(state, state_uri)
        if setup is not None and setup.get('vertex'):
            connection_id = release_tenant_setup.model_connection_id(context)
            context['model_connection'] = {'operation_id': connection_id,
                'label': 'Google Agent Platform', 'binding': setup['vertex']['binding']}
            connection = browser(directory, context, 'prepare-model', state)
            require(connection['connection_id'] == connection_id and connection['revision'] == 1,
                    'Prepared model connection differs from the enrolled operation')
        context['fixture'] = prepare_fixture(directory, context, state, expires, native_release_id=None)
        contexts.append((context, state))
    record = retry_mutation(rollout, rollout.update_tests, record['digest'], {'stage': stage,
        'tenants': [context['identity'] for context, _ in contexts]}, 'bind', storage)
    for context, state in contexts:
        for peer, peer_state in contexts:
            if peer['origin'] != context['origin']:
                context['peer'] = {'tenant_id': peer['identity']['tenant_id'], 'public_url': peer['origin'],
                                   'thread_id': json.loads(peer_state.read_bytes())['thread_id']}
    cohort_preview = refresh_cohort_preview(record, config, contexts, rollout, storage, directory)
    record = qualify_cohort(contexts, record, stage, workflow, directory, prefix, rollout, storage, key, manager, config, cohort_preview)
    if not baseline:
        require(stable_selection(manager, config) == before, 'Protected stable selection changed during test stage')
    return record


def deletion_verification(manager, identifier):
    """Use the deletion owner after its tenant's Access service has been retired."""
    try:
        verified = manager.call('GET', '/v1/tenants/' + identifier + '/deletion')
    except ManagerError as error:
        if error.status == 409:
            # This endpoint reports an incomplete deletion as a conflict.
            return {'tenant_id': identifier, 'deleted': False}, None
        if error.status != 503:
            raise
        tenant = manager.call('GET', '/v1/tenants/' + identifier)
        operation_id = tenant.get('operation_id')
        require(tenant.get('tenant_id') == identifier and tenant.get('state') == 'deleted'
                and tenant.get('route_enabled') is False
                and isinstance(operation_id, str)
                and re.fullmatch(r'[A-Za-z0-9._-]{1,128}', operation_id),
                'Tenant deletion is not terminal')
        operation = manager.call('GET', '/v1/operations/' + operation_id)
        require(operation.get('operation_id') == operation_id
                and operation.get('tenant_id') == identifier
                and operation.get('desired') == 'absent' and operation.get('status') == 'deleted'
                and operation.get('resume_required') is not True,
                'Tenant deletion operation is not complete')
        # The manager persists Deleted only after its provisioner destroys the
        # tenant namespaces. Rechecking Access would depend on the deleted cohort.
        return {'tenant_id': identifier, 'deleted': True}, {
            'tenant': tenant, 'operation': operation}
    require(verified.get('tenant_id') == identifier and type(verified.get('deleted')) is bool,
            'Invalid deletion verification')
    return verified, None


def cleanup(record, rollout, storage, key, directory, config, manager):
    descriptor = cohort_cleanup_descriptor(record, config)
    incomplete_repair = (record.get('status') == 'cleanup_required' and not record.get('baseline_repair', {}).get('tenant_only')
                         and record.get('baseline_repair', {}).get('status') != 'complete')
    if incomplete_repair:
        import release_baseline_repair
        before = release_baseline_repair.protected_state(config)
    else:
        before = stable_selection(manager, config)
    production = record['production_test']
    receipts = []
    verifications = []
    deleted_identities = set()
    for stage in production['stages'].values():
        for tenant in stage['tenants']:
            identifier = tenant['tenant_id']
            owned = (identifier, tenant['operation_id'])
            if owned in deleted_identities:
                continue
            deleted_identities.add(owned)
            require(identifier not in config['protected_tenant_ids'], 'Protected tenant cleanup forbidden')
            verified, terminal = deletion_verification(manager, identifier)
            owner = manager.call('GET', '/v1/tenants/' + identifier + '/release-test')
            require(owner['enrollment']['release_id'] == record['digest']
                    and owner['operation_id'] == tenant['operation_id'], 'Cleanup owner mismatch')
            deadline = time.time() + 1200
            deleted = None
            while not verified['deleted'] and time.time() < deadline:
                try:
                    deleted = manager.call('DELETE', '/v1/tenants/' + identifier + '/release-test', {
                        'release_id': record['digest'], 'workflow_run_id': str(production['workflow_run_id'])})
                except ManagerError as error:
                    if error.status != 409:
                        raise
                    # Cascading workspace deletion is asynchronous. Keep the
                    # same owned request and verify its effects before retrying.
                    deleted = None
                if deleted and deleted['state'] == 'deleted':
                    verified, terminal = deletion_verification(manager, identifier)
                    require(verified == {'tenant_id': identifier, 'deleted': True}, 'Deletion is not verified')
                    break
                time.sleep(10)
                verified, terminal = deletion_verification(manager, identifier)
            require(verified['deleted'], 'Release-owned tenant cleanup is incomplete')
            receipts.append({'tenant_id': identifier, 'operation_id': tenant['operation_id'],
                'deletion_operation_id': deleted['operation_id'] if deleted else
                    terminal['operation']['operation_id'] if terminal else None, 'status': 'absent'})
            verification = {'tenant_id': identifier, 'response': verified, 'checked_at': int(time.time())}
            if terminal:
                verification['terminal_deletion'] = terminal
            verifications.append(verification)
    cohort = cleanup_cohort(descriptor, record, rollout, storage, directory)
    after = (release_baseline_repair.protected_state(config) if incomplete_repair
             else stable_selection(manager, config))
    require(after == before, 'Protected stable selection changed during cleanup')
    receipt = {'schema_version': 1, 'producer': PRODUCER,
        'workflow_run_id': production['workflow_run_id'], 'release_id': record['digest'],
        'completed_at': int(time.time()), 'tenants': receipts,
        'evidence': immutable_json(storage, rollout, directory,
            rollout.PREFIX + '/releases/tracks/' + record['digest'] + '/cleanup',
            {'tenants': receipts, 'deletion_verifications': verifications, 'release_cohort': cohort})}
    path = directory / 'cleanup.json'
    path.write_bytes(rollout.tracks.encoded(receipt))
    return retry_mutation(rollout, rollout.complete_cleanup, record['digest'], path, storage)


def next_step(result, rollout, storage, key, directory):
    require(os.environ.get('GITHUB_WORKFLOW_REF') == PRODUCER
            and os.environ.get('GITHUB_REF') == 'refs/heads/main',
            'Production release tests require the protected main workflow')
    config = configuration()
    live = storage.get(rollout.LIVE)
    require(live is not None, 'Published general release must be available')
    config = dict(config, general_entry=rollout.verify(live[0], key)['tracks']['general-release'])
    manager = Manager(config)
    record = result.get('candidate')
    require(record and record['digest'] == result['digest'], 'Durable release candidate required')
    if result['status'] in ('early-qualified', 'cleanup-required'):
        return cleanup(record, rollout, storage, key, directory, config, manager)
    return run_stage(record, result['stage'], rollout, storage, key, directory, config, manager)
