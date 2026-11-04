"""Verify an operator-owned test manager and confine its fixture requests."""
import json
import re
import subprocess
import time
import urllib.parse


def require(ok, message):
    if not ok:
        raise ValueError(message)


def verify(value, config, runner=subprocess.check_output):
    fields = {'schema_version', 'project_id', 'region', 'service', 'uid', 'url',
              'release_id', 'workflow_run_id', 'tenant_ids', 'image'}
    require(isinstance(value, dict) and set(value) == fields and value['schema_version'] == 1,
            'Invalid operator test manager descriptor')
    cohort = config.get('release_cohort', {})
    release = cohort.get('release_id', '')
    require(re.fullmatch('[a-f0-9]{64}', release) is not None
            and value['release_id'] == release
            and str(value['workflow_run_id']) == str(cohort.get('workflow_run_id'))
            and time.time() < cohort.get('expires_at', 0), 'Test manager cohort changed or expired')
    tenants = {'rt-' + release[:12] + '-' + role for role in ('p', 'e1', 'e2')}
    require(isinstance(value['tenant_ids'], list) and len(value['tenant_ids']) == 3
            and set(value['tenant_ids']) == tenants
            and not tenants.intersection(config['protected_tenant_ids']), 'Test manager tenant scope differs')
    require(value['project_id'] == 'oss-dashboard-512906' and value['region'] == 'us-central1'
            and re.fullmatch(r'tenant-manager-candidate-[a-z0-9-]{1,39}', value['service'])
            and re.fullmatch(r'[a-f0-9-]{36}', value['uid']), 'Test manager location or ownership is invalid')
    url = urllib.parse.urlsplit(value['url'])
    require(url.scheme == 'https' and url.hostname and url.hostname.endswith('.run.app')
            and not url.username and not url.password and not url.port
            and not url.query and not url.fragment and url.path == '', 'Test manager must use its canonical Cloud Run origin')
    require(re.fullmatch(r'us-central1-docker.pkg.dev/oss-foundry/dashboard/tenant-manager@sha256:[a-f0-9]{64}', value['image']),
            'Test manager image must be immutable')
    base = ['gcloud', 'run', 'services']
    scope = ['--project=' + value['project_id'], '--region=' + value['region'], '--format=json']
    service = json.loads(runner(base + ['describe', value['service'], *scope], timeout=30, stderr=subprocess.DEVNULL))
    metadata = service['metadata']
    labels = metadata.get('labels', {})
    require(metadata.get('name') == value['service'] and metadata.get('uid') == value['uid']
            and labels.get('managed-by') == 'dashboard-manager-candidate'
            and labels.get('dashboard-candidate') == value['service']
            and labels.get('system-release-prefix') == release[:32]
            and labels.get('system-release-suffix') == release[32:]
            and labels.get('system-release-workflow') == str(value['workflow_run_id']), 'Test manager resource ownership changed')
    status = service['status']
    require(status.get('url') == value['url'] and any(c.get('type') == 'Ready' and c.get('status') == 'True'
            for c in status.get('conditions', [])), 'Test manager origin or readiness changed')
    ready = status.get('latestReadyRevisionName')
    require(isinstance(ready, str) and ready and status.get('latestCreatedRevisionName') == ready
            and sum(row.get('percent', 0) for row in status.get('traffic', [])
                    if row.get('revisionName') == ready) == 100,
            'Test manager traffic does not select the verified revision')
    spec = service['spec']['template']['spec']
    require(len(spec['containers']) == 1 and spec['containers'][0]['image'] == value['image']
            and re.fullmatch(r'candidate-[a-z0-9-]+@oss-dashboard-512906.iam.gserviceaccount.com', spec['serviceAccountName']),
            'Test manager runtime identity or image changed')
    environment = spec['containers'][0].get('env', [])
    require(len({row['name'] for row in environment}) == len(environment), 'Duplicate test manager environment')
    environment = {row['name']: row.get('value') for row in environment}
    try:
        publication = json.loads(environment.get('TENANT_PUBLICATION_SCOPE_JSON', ''))
        services = json.loads(environment.get('TENANT_RELEASE_TEST_SERVICES_JSON', ''))
    except (TypeError, ValueError):
        raise ValueError('Test manager scope must be explicit operator configuration') from None
    require(isinstance(publication, dict) and set(publication) == {'namespace', 'tenant_ids'}
            and publication['namespace'] == 'platform-tenant-ingress-' + release[:12]
            and isinstance(publication['tenant_ids'], list) and len(publication['tenant_ids']) == 3
            and set(publication['tenant_ids']) == tenants
            and services == config.get('release_test_services'), 'Test manager publication or service scope differs')
    state = environment.get('TENANT_STATE_BUCKET', '')
    require(isinstance(state, str) and re.fullmatch(r'[a-z0-9][a-z0-9.-]+', state)
            and 'candidate' in state.split('-'), 'Test manager requires a dedicated candidate state bucket')
    policy = json.loads(runner(base + ['get-iam-policy', value['service'], *scope], timeout=30, stderr=subprocess.DEVNULL))
    members = {m for binding in policy.get('bindings', []) if binding.get('role') == 'roles/run.invoker'
               for m in binding.get('members', [])}
    require('serviceAccount:system-release-automation@oss-foundry.iam.gserviceaccount.com' in members
            and not members.intersection({'allUsers', 'allAuthenticatedUsers'}), 'Test manager invocation is not private or authorized')
    return value


class Route:
    def __init__(self, config):
        self.primary = config['manager_url'].rstrip('/')
        self.invoker = config.get('manager_invoker_service_account')
        self.protected = set(config.get('protected_tenant_ids', []))
        self.target = verify(config['test_manager'], config) if config.get('test_manager') else None
        self.operations = set()

    def select(self, method, path, body):
        if self.target is None:
            return self.primary, self.invoker
        match = re.fullmatch(r'/v1/tenants/([a-z][a-z0-9-]{0,62})(?:/(release-test|runtime|deletion))?', path)
        if match:
            tenant = match[1]
            if tenant in self.target['tenant_ids'] and method in {'GET', 'PUT', 'DELETE'}:
                return self.target['url'], None
            if tenant in self.protected and method == 'GET':
                return self.primary, self.invoker
        operation = re.fullmatch(r'/v1/operations/([A-Za-z0-9._-]{1,128})', path)
        if operation and method == 'GET' and operation[1] in self.operations:
            return self.target['url'], None
        if (path == '/v1/runtime/tracks/canary' and method == 'POST' and isinstance(body, dict)
                and body.get('tenant_id') in self.target['tenant_ids']
                and body.get('release_id') == self.target['release_id']):
            return self.target['url'], None
        raise ValueError('Request escapes the verified test manager scope')

    def observe(self, path, data):
        if self.target is None or not isinstance(data, dict):
            return
        match = re.fullmatch(r'/v1/tenants/([a-z][a-z0-9-]{0,62})(?:/(release-test|runtime|deletion))?', path)
        if match and match[1] in self.target['tenant_ids'] and isinstance(data.get('operation_id'), str):
            require(data.get('tenant_id', match[1]) == match[1], 'Test manager response escaped tenant scope')
            require(re.fullmatch(r'[A-Za-z0-9._-]{1,128}', data['operation_id']), 'Invalid owned operation ID')
            self.operations.add(data['operation_id'])
