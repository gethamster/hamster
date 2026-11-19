import base64
import copy
import hashlib
import io
import json
from pathlib import Path
import tempfile
import time
import unittest
from unittest import mock
import uuid

import release_fixture_kubernetes as kube
import release_fixture_transport as base
import release_preview_fixture as preview

REAL_CLOUD_LOGS = kube.cloud_logs
REAL_OCI_PROOF = kube.oci_proof
REAL_DEPENDENCY_PROOF = kube.dependency_proof


class KubernetesTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name).resolve()
        release = 'a' * 64
        tenant = 'rt-' + release[:12] + '-p'
        uid = str(uuid.uuid4())
        self.context = dict(release_id=release, digest='b' * 64, stage='developer-preview',
            workflow_run_id='123', project_id='tenant-project',
            identity=dict(tenant_id=tenant, operation_id=str(uuid.UUID(bytes=hashlib.sha256(
                f'{release}:123:{tenant}:provision'.encode()).digest()[:16])),
                target='kubernetes-linux-x86_64', installation_id=uid, instance_id=uid,
                public_url='https://' + tenant + '.example.com'),
            seed=dict(actor_id=str(uuid.uuid4()), organization_id=str(uuid.uuid4()),
                      conversation_id=str(uuid.uuid4()), project_id='actual-project'),
            kubernetes=dict(project_id='systems-project', location='us-central1', cluster='team-systems'),
            fixture=dict(ca_pem='-----BEGIN CERTIFICATE-----\npublic\n-----END CERTIFICATE-----'))
        self.namespace = 'team-' + tenant
        self.objects = {}
        self.objects[('namespace', self.namespace)] = dict(metadata=dict(name=self.namespace, uid=uid,
            labels={'platform.tryhamster.dev/tenant': tenant, 'app.kubernetes.io/managed-by': 'oss-tenant-manager'}))
        self.digests = {name: str(index) * 64 for index, name in enumerate(('agent', 'studio', 'nginx', 'postgres'), 1)}
        self.context['entry'] = dict(targets={kube.TARGET: dict(components=list(self.digests))},
            components={name: dict(artifacts={kube.TARGET: dict(uri='oci://docker.io/fixture/' + name
                + '@sha256:' + digest, sha256=digest, bytes=100)}) for name, digest in self.digests.items()})
        self.objects[('configmap', 'system-release')] = self.object('system-release', data={
            'snapshot.json': json.dumps(dict(track='developer-preview', manifest_digest='b' * 64,
                                             artifact_digests=self.digests))})
        agent_env = dict(SYSTEM_AGENT_SANDBOX_BACKEND='openshell',
            SYSTEM_AGENT_OPENSHELL_ENDPOINT='https://access.internal.example.com',
            SYSTEM_AGENT_OPENSHELL_WORKSPACE=tenant, SYSTEM_AGENT_OPENSHELL_WORKLOAD_TEMPLATE='system-agent')
        self.pods = [self.pod('native-agent-0', [('native-agent', 'agent')], agent_env),
                     self.pod('studio-abc', [('studio', 'studio'), ('studio-proxy', 'nginx')]),
                     self.pod('postgres-0', [('postgres', 'postgres')])]
        self.objects[('pods', None)] = dict(items=self.pods)
        self.objects[('pod', 'native-agent-0')] = self.pods[0]
        self.objects[('events', None)] = dict(items=[])
        self.identity = dict(issuer=self.context['identity']['public_url'], subject='runtime-subject',
            audience='api-project', client_id='runtime-client', client_secret_file='/run/system-identity/runtime.secret',
            introspection_client_id='api-client', introspection_client_secret_file='/run/system-identity/api.secret',
            scopes=['openid'], max_lifetime_seconds=300)
        encode = lambda value: base64.b64encode(value.encode()).decode()
        self.objects[('secret', 'runtime-identity')] = self.object('runtime-identity', data={
            'runtime.json': encode(json.dumps(self.identity)), 'runtime.secret': encode('private-runtime-secret'),
            'api.secret': encode('private-api-secret')})
        self.objects[('secret', 'native-env')] = self.object('native-env', data={key: encode(value) for key, value in dict(
            SYSTEM_AGENT_SERVICE_SUBJECT='runtime-subject', SYSTEM_AGENT_OPENSHELL_WORKLOAD_TEMPLATE_VERSION='1',
            SYSTEM_AGENT_OPENSHELL_IMAGE='registry.example/guest@sha256:' + 'c' * 64).items()})
        self.calls = []
        cloud = mock.patch.object(kube, 'cloud_logs', return_value=dict(query='scoped', entries=[], raw='[]', errors=[]))
        cloud.start()
        self.addCleanup(cloud.stop)
        proof = mock.patch.object(kube, 'oci_proof', side_effect=lambda pin: dict(
            root_reference=pin['uri'][6:], platform_reference=pin['uri'][6:],
            platform_sha256=pin['sha256'], config_digest='sha256:' + 'f' * 64))
        self.proof = proof.start()
        self.addCleanup(proof.stop)

    def object(self, name, **value):
        return dict(metadata=dict(name=name, namespace=self.namespace, uid=str(uuid.uuid4())), **value)

    def pod(self, name, containers, env=None):
        return self.object(name,
            spec=dict(containers=[dict(name=container,
                image=self.context['entry']['components'][component]['artifacts'][kube.TARGET]['uri'][6:],
                env=[dict(name=k, value=v) for k, v in (env or {}).items()]) for container, component in containers]),
            status=dict(phase='Running', containerStatuses=[dict(name=container, ready=True,
                imageID='registry/image@sha256:' + self.digests[component], restartCount=0, state=dict(running={}))
                for container, component in containers]))

    def command(self, command, timeout=180, env=None):
        self.calls.append(command)
        self.assertEqual(Path(env['KUBECONFIG']).parent.parent, self.root)
        if command[0] == 'gcloud':
            self.assertIn('--dns-endpoint', command)
            self.assertIn('--project=systems-project', command)
            return b''
        self.assertIn('--namespace=' + self.namespace, command)
        if 'get' in command:
            index = command.index('get')
            kind, name = command[index + 1], command[index + 2]
            return json.dumps(self.objects[(kind, None if name == '-o=json' else name)]).encode()
        if 'logs' in command:
            return self.logs.encode()
        raise AssertionError(command)

    def cluster(self):
        directory = self.root / 'context'
        directory.mkdir(exist_ok=True)
        with mock.patch.object(base, 'run', side_effect=self.command):
            return kube.Cluster(self.context, directory)

    def test_namespace_uid_binds_both_runtime_identities_and_rejects_replacement(self):
        self.cluster()
        self.objects[('namespace', self.namespace)]['metadata']['uid'] = str(uuid.uuid4())
        with self.assertRaisesRegex(ValueError, 'namespace'):
            self.cluster()
        self.assertFalse(any('secret' in command for command in self.calls))

    def test_normal_runtime_credentials_are_minted_without_exporting_secrets(self):
        cluster = self.cluster()
        def mint(config, read, now):
            self.assertEqual(config['subject'], 'runtime-subject')
            self.assertEqual(read('/run/system-identity/runtime.secret'), b'private-runtime-secret')
            with self.assertRaises(ValueError):
                read('/etc/unrelated')
            return dict(access_token='short-lived-bearer', expires_at=now() + 240)
        with mock.patch.object(base, 'run', side_effect=self.command), mock.patch.object(kube.identity, 'mint', side_effect=mint):
            token = cluster.token()
        self.assertEqual(token['access']['workspace'], self.context['identity']['tenant_id'])
        self.assertNotIn('private-runtime-secret', repr(self.calls))
        self.assertFalse(any('exec' in command or 'apply' in command for command in self.calls))

    def test_candidate_digest_and_running_image_are_checked_before_credentials(self):
        cluster = self.cluster()
        self.pods[0]['status']['containerStatuses'][0]['imageID'] = 'wrong'
        with mock.patch.object(base, 'run', side_effect=self.command), self.assertRaisesRegex(ValueError, 'artifact'):
            cluster.token()
        self.assertFalse(any('secret' in command for command in self.calls))

    def test_studio_without_a_proxy_container_is_covered_by_its_nginx_init_step(self):
        studio = self.pod('studio-abc', [('studio', 'studio')])
        image = self.context['entry']['components']['nginx']['artifacts'][kube.TARGET]['uri'][6:]
        studio['spec']['initContainers'] = [dict(name='runtime-identity-files', image=image)]
        studio['status']['initContainerStatuses'] = [dict(name='runtime-identity-files',
            imageID='registry/image@sha256:' + self.digests['nginx'], state=dict(terminated=dict(exitCode=0)))]
        self.pods[1] = studio
        cluster = self.cluster()
        with mock.patch.object(base, 'run', side_effect=self.command):
            cluster.verify_release()
        studio['status']['initContainerStatuses'][0]['imageID'] = 'wrong'
        with mock.patch.object(base, 'run', side_effect=self.command), self.assertRaisesRegex(ValueError, 'Init container'):
            cluster.verify_release()
        studio['spec']['initContainers'] = []
        with mock.patch.object(base, 'run', side_effect=self.command), self.assertRaisesRegex(ValueError, 'coverage'):
            cluster.verify_release()

    def test_index_child_matches_only_with_original_root_spec_and_cached_proof(self):
        cluster = self.cluster()
        child = 'e' * 64
        original = self.proof.side_effect
        self.proof.side_effect = lambda pin: {**original(pin), 'platform_sha256': child} if pin['sha256'] == self.digests['agent'] else original(pin)
        self.pods[0]['status']['containerStatuses'][0]['imageID'] = 'containerd://sha256:' + child
        with mock.patch.object(base, 'run', side_effect=self.command):
            cluster.verify_release()
            self.pods[0]['status']['containerStatuses'][0]['imageID'] = 'registry/agent@sha256:' + self.digests['agent']
            cluster.verify_release()
            self.assertEqual(self.proof.call_count, len(self.digests))
            self.pods[0]['spec']['containers'][0]['image'] = 'docker.io/fixture/agent@sha256:' + child
            with self.assertRaisesRegex(ValueError, 'artifact'):
                cluster.verify_release()
            self.pods[0]['spec']['containers'][0]['image'] = self.context['entry']['components']['agent']['artifacts'][kube.TARGET]['uri'][6:]
            self.pods[0]['status']['containerStatuses'][0]['imageID'] = 'containerd://sha256:' + 'f' * 64
            with self.assertRaisesRegex(ValueError, 'artifact'):
                cluster.verify_release()

    def test_delivery_owner_uses_same_signed_agent_pin_only_for_exact_stateful_workload(self):
        owner = self.pod('delivery-thread-owner-0', [('delivery-thread-owner', 'agent')])
        owner['metadata']['labels'] = {'app.kubernetes.io/name': 'delivery-thread-owner'}
        owner['metadata']['ownerReferences'] = [dict(apiVersion='apps/v1', kind='StatefulSet',
            name='delivery-thread-owner', uid=str(uuid.uuid4()), controller=True)]
        self.pods.append(owner)
        cluster = self.cluster()
        with mock.patch.object(base, 'run', side_effect=self.command):
            cluster.verify_release()
            owner['spec']['containers'][0]['image'] = 'docker.io/unrelated/owner@sha256:' + 'f' * 64
            with self.assertRaisesRegex(ValueError, 'artifact'):
                cluster.verify_release()
            owner['spec']['containers'][0]['image'] = self.context['entry']['components']['agent']['artifacts'][kube.TARGET]['uri'][6:]
            for field in ('name', 'labels', 'ownerReferences'):
                saved = copy.deepcopy(owner['metadata'][field])
                owner['metadata'][field] = {'labels': {}, 'ownerReferences': [], 'name': 'other'}[field]
                with self.assertRaisesRegex(ValueError, 'exact enrolled StatefulSet'):
                    cluster.verify_release()
                owner['metadata'][field] = saved

    def test_existing_oci_resolver_verifies_index_and_child_bytes_without_pulling(self):
        child = json.dumps(dict(schemaVersion=2, config=dict(digest='sha256:' + 'c' * 64), layers=[])).encode()
        digest = hashlib.sha256(child).hexdigest()
        root = json.dumps(dict(schemaVersion=2, manifests=[dict(digest='sha256:' + digest, size=len(child),
            platform=dict(os='linux', architecture='amd64'))])).encode()
        root_digest = hashlib.sha256(root).hexdigest()
        pin = dict(uri='oci://docker.io/fixture/agent@sha256:' + root_digest, sha256=root_digest, bytes=len(root))
        calls = []
        def command(args, timeout=180):
            calls.append(args)
            self.assertEqual(args[:4], ['docker', 'buildx', 'imagetools', 'inspect'])
            return root if args[4].endswith(root_digest) else child
        with mock.patch.object(base, 'run', side_effect=command):
            proof = REAL_OCI_PROOF(pin)
        self.assertEqual(proof['platform_sha256'], digest)
        self.assertTrue(proof['root_reference'].endswith(root_digest))
        self.assertEqual(len(calls), 2)
        with mock.patch.object(base, 'run', return_value=root + b'tampered'):
            with self.assertRaisesRegex(ValueError, 'checksum'):
                REAL_OCI_PROOF(pin)

    def baseline(self, started):
        preview.save(self.root / (self.context['identity']['tenant_id'] + '-kubernetes-baseline.json'), dict(
            installation_id=self.context['identity']['installation_id'], manifest_digest=self.context['digest'],
            started_at=started - 1, pods=kube.pod_state(self.pods)))

    def test_interval_evidence_collects_scoped_errors_and_restart_changes(self):
        end = int(time.time())
        start = end - 300
        self.baseline(start)
        self.pods[0]['status']['containerStatuses'][0]['restartCount'] = 1
        fmt = lambda value: kube.datetime.datetime.fromtimestamp(value, kube.datetime.timezone.utc).isoformat()
        self.logs = fmt(start - 2) + ' ERROR old\n' + fmt(start + 10) + ' ERROR candidate\n'
        with mock.patch.object(base, 'run', side_effect=self.command):
            evidence = base.collect(self.context, start, end, self.root)
        self.assertEqual(len(evidence['restarts']), 1)
        self.assertEqual(len(evidence['logs']), 4)
        self.assertTrue(all('candidate' in row['line'] for row in evidence['logs']))
        self.assertTrue(all('--since-time=' + fmt(start).replace('+00:00', 'Z') in command
                            for command in self.calls if 'logs' in command))

    def test_unhealthy_pod_preserves_failure_evidence_instead_of_passing(self):
        end = int(time.time())
        self.baseline(end - 300)
        self.pods[0]['status']['containerStatuses'][0]['ready'] = False
        self.logs = ''
        with mock.patch.object(base, 'run', side_effect=self.command):
            evidence = base.collect(self.context, end - 300, end, self.root)
        self.assertIn('verification_error', evidence['logs'][0])
        self.assertEqual(len(evidence['raw_logs']), 4)

    def test_foreign_access_forward_namespace_is_rejected(self):
        cluster = self.cluster()
        cluster.connection['access_forward'] = dict(namespace='customer', service='sandbox-access', port=443)
        with self.assertRaisesRegex(ValueError, 'trusted platform'):
            cluster.forward('https://access.internal.example.com')

    def test_structured_success_is_not_mistaken_for_an_error(self):
        self.assertFalse(kube.unexpected('{"level":"INFO","error":null,"status":200}'))
        self.assertTrue(kube.unexpected('{"level":"ERROR","message":"failed"}'))
        self.assertTrue(kube.unexpected('{"status_code":503}'))
        self.assertTrue(kube.unexpected('panic: failed'))
        self.assertFalse(kube.unexpected('Documentation explains error handling.'))

    def test_logfmt_errors_and_status_are_not_hidden_by_info_level(self):
        self.assertFalse(kube.unexpected('time=2026-11-01T23:48:01Z level=INFO msg="request served" status=200'))
        self.assertTrue(kube.unexpected('time=2026-11-01T23:48:01Z level=ERROR msg="request failed"'))
        self.assertTrue(kube.unexpected('time=2026-11-01T23:48:01Z level=INFO status=503'))
        self.assertTrue(kube.unexpected('severity="fatal" msg="runtime stopped"'))
        self.assertFalse(kube.unexpected('level=INFO msg="documentation: status=503 and level=ERROR"'))

    def test_cloud_severity_defers_only_to_explicit_benign_application_logs(self):
        benign = [dict(textPayload='time=2026-11-01T23:48:01Z level=INFO status=200'),
                  dict(jsonPayload=dict(level='debug', status=200, error=None))]
        for payload in benign:
            self.assertFalse(kube.cloud_failure(dict(severity='ERROR', **payload)))
        for payload in [dict(textPayload='unclassified failure'),
                        dict(textPayload='level=WARN msg="unexpected condition"'),
                        dict(textPayload='level=INFO status=503'),
                        dict(jsonPayload=dict(level='info', status_code=502)),
                        dict(jsonPayload=dict(level='INFO', error='request failed')),
                        dict(textPayload='level=INFO status=200', httpRequest=dict(status=500))]:
            self.assertTrue(kube.cloud_failure(dict(severity='ERROR', **payload)))
        self.assertTrue(kube.cloud_failure(dict(severity='INFO', textPayload='level=ERROR msg="failed"')))
        self.assertTrue(kube.cloud_failure(dict(severity='INFO', jsonPayload=dict(status='503'))))

    def test_standard_component_levels_do_not_inherit_stderr_severity(self):
        benign = [
            '2026-11-01 23:48:52.438 UTC [70] LOG:  checkpoint complete',
            '2026/11/01 23:46:32 [notice] 1#1: worker process 23 exited with code 0',
            '\x1b[2m2026-11-01T23:46:44.111893Z\x1b[0m \x1b[32m INFO\x1b[0m application started',
        ]
        for message in benign:
            self.assertFalse(kube.cloud_failure(dict(severity='ERROR', textPayload=message)), message)
        failures = [
            '2026-11-01 23:48:52.438 UTC [70] ERROR:  query failed',
            '2026/11/01 23:46:32 [error] 1#1: upstream failed',
            '\x1b[2m2026-11-01T23:46:44.111893Z\x1b[0m \x1b[31m ERROR\x1b[0m application failed',
            '2026/11/01 23:46:32 [notice] 1#1: worker process 23 exited with code 1',
            '2026-11-01 23:48:52.438 UTC [70] LOG: server process 1 was terminated by signal 11',
        ]
        for message in failures:
            self.assertTrue(kube.cloud_failure(dict(severity='INFO', textPayload=message)), message)

    def test_cloud_query_filters_info_before_the_bound_and_retains_underreported_errors(self):
        cluster = self.cluster()
        now = int(time.time())
        labels = dict(project_id=cluster.project, location=cluster.location,
                      cluster_name=cluster.cluster, namespace_name=cluster.namespace)
        common = dict(resource=dict(type='k8s_container', labels=labels),
                      timestamp=kube.datetime.datetime.fromtimestamp(now - 1, kube.datetime.timezone.utc).isoformat())
        rows = [dict(common, severity='ERROR', textPayload='level=INFO status=200'),
                dict(common, severity='ERROR', jsonPayload=dict(level='INFO', status=200)),
                dict(common, severity='INFO', textPayload='level=INFO status=503'),
                dict(common, severity='ERROR', textPayload='unknown error')]
        def command(args, **kwargs):
            query = args[3]
            self.assertIn('AND (', query)
            self.assertIn('NOT (', query)
            self.assertIn('jsonPayload.level', query)
            self.assertIn('textPayload =~', query)
            self.assertIn('httpRequest.status', query)
            self.assertIn('--limit=201', args)
            kwargs['stdout'].write(json.dumps(rows).encode())
            return mock.Mock(returncode=0)
        with mock.patch.object(kube.subprocess, 'run', side_effect=command):
            result = REAL_CLOUD_LOGS(cluster, now - 60, now)
        self.assertEqual(result['entries'], rows[2:])
        self.assertEqual(result['errors'], [])
        self.assertEqual(json.loads(result['raw']), rows)

    def test_cloud_logs_are_exactly_scoped_and_preserve_failures(self):
        cluster = self.cluster()
        end = int(time.time())
        start = end - 300
        entry = dict(resource=dict(type='k8s_container', labels=dict(project_id=cluster.project,
            location=cluster.location, cluster_name=cluster.cluster, namespace_name=cluster.namespace)),
            timestamp=kube.datetime.datetime.fromtimestamp(start + 1, kube.datetime.timezone.utc).isoformat(),
            severity='ERROR', textPayload='candidate failure')
        def command(args, **kwargs):
            self.assertEqual(args[:3], ['gcloud', 'logging', 'read'])
            query = args[3]
            for term in ('resource.type="k8s_container"', 'resource.labels.project_id="systems-project"',
                         'resource.labels.location="us-central1"', 'resource.labels.cluster_name="team-systems"',
                         'resource.labels.namespace_name="' + self.namespace + '"', 'timestamp>=', 'timestamp<=',
                         'severity>=ERROR'):
                self.assertIn(term, query)
            self.assertIn('--project=systems-project', args)
            kwargs['stdout'].write(json.dumps([entry]).encode())
            return mock.Mock(returncode=0)
        with mock.patch.object(kube.subprocess, 'run', side_effect=command):
            result = REAL_CLOUD_LOGS(cluster, start, end)
        self.assertEqual(result['entries'], [entry])
        self.assertEqual(result['errors'], [])
        self.assertIn('candidate failure', result['raw'])
        entry['resource']['labels']['namespace_name'] = 'another-tenant'
        with mock.patch.object(kube.subprocess, 'run', side_effect=command):
            result = REAL_CLOUD_LOGS(cluster, start, end)
        self.assertIn({'error': 'invalid_cloud_log_evidence'}, result['errors'])

    def test_cloud_log_truncation_and_fetch_failure_cannot_pass(self):
        cluster = self.cluster()
        now = int(time.time())
        def command(_args, **kwargs):
            kwargs['stdout'].write(json.dumps([{}] * 201).encode())
            return mock.Mock(returncode=1)
        with mock.patch.object(kube.subprocess, 'run', side_effect=command):
            result = REAL_CLOUD_LOGS(cluster, now - 300, now)
        self.assertIn({'error': 'cloud_log_collection_failed'}, result['errors'])
        self.assertIn({'error': 'cloud_log_evidence_truncated', 'rows': 201}, result['errors'])

    def test_prepare_dispatch_preserves_only_fixture_and_observation_baseline(self):
        test = self
        access = dict(endpoint='https://access.internal.example.com',
            workspace=self.context['identity']['tenant_id'], workload_template='system-agent',
            workload_template_version='1', sandbox_image='registry/guest@sha256:' + 'c' * 64,
            ca_pem=self.context['fixture']['ca_pem'])
        cluster = mock.Mock()
        cluster.tenant = self.context['identity']['tenant_id']
        cluster.image_proofs = {}
        cluster.token.return_value = dict(access_token='bounded-private-token',
            expires_at=int(time.time()) + 240, access=access)
        cluster.forward.return_value = (None, None)
        cluster.verify_release.return_value = ({}, self.pods)
        class Process:
            returncode = None
            def __init__(self, command, **kwargs):
                config = preview.private_json(Path(command[-2]))
                test.assertEqual(config['tenant_id'], test.context['identity']['tenant_id'])
                durable = {**preview.intent(config), 'phase': 'ready', 'sandbox_id': str(uuid.uuid4())}
                preview.save(Path(command[-1]), durable)
                self.stdout = io.BytesIO(json.dumps({key: durable[key] for key in
                    ('conversation_id', 'sandbox_name', 'sandbox_id', 'create_request_id', 'port', 'body_marker')}).encode())
            def poll(self):
                return self.returncode
            def wait(self, timeout):
                self.returncode = 0
                return 0
        with mock.patch.object(kube, 'Cluster', return_value=cluster), \
             mock.patch.object(kube.subprocess, 'Popen', Process), mock.patch.object(base, 'stop'):
            result = base.prepare(self.context, self.root, int(time.time()) + 3600, native_release_id=None)
        self.assertEqual(result['conversation_id'], self.context['seed']['conversation_id'])
        files = list(self.root.iterdir())
        self.assertEqual(len(files), 2)
        for path in files:
            self.assertTrue(path.is_file())
            self.assertNotIn('bounded-private-token', path.read_text())


class CohortTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.release = 'a' * 64
        self.descriptor = dict(schema_version=1, release_id=self.release, workflow_run_id='123',
            expires_at=int(time.time()) + 3600,
            systems=dict(project_id='systems-project', location='us-central1', cluster='team-systems'),
            sandboxes=dict(project_id='sandbox-project', location='us-central1', cluster='tenant-sandboxes'),
            resources=[dict(cluster=kind, kind='Namespace', name='release-' + self.release[:12] + '-' + suffix,
                            namespace=None, uid=str(uuid.uuid4()))
                       for kind, suffix in (('systems', 'services'), ('sandboxes', 'gateway'))])
        self.images = {name: 'ghcr.io/fixture/' + name + '@sha256:' + str(index) * 64
                       for index, name in enumerate(('access', 'preview', 'gateway', 'adapter', 'nginx'), 1)}
        self.objects = {}
        self.calls = []
        for row in self.descriptor['resources']:
            namespace = row['name']
            self.objects[(namespace, 'namespace', namespace)] = dict(metadata=dict(name=namespace, uid=row['uid'],
                labels={'app.kubernetes.io/managed-by': 'oss-release-cohort',
                        'platform.tryhamster.dev/release-cohort': self.release[:12]},
                annotations={'platform.tryhamster.dev/release-id': self.release,
                             'platform.tryhamster.dev/workflow-run': '123',
                             'platform.tryhamster.dev/expires-at': str(self.descriptor['expires_at'])}))
            self.objects[(namespace, 'events', None)] = dict(items=[])
            if row['cluster'] == 'systems':
                pods = [self.pod(namespace, 'access-abc', [('sandbox-access', 'access'), ('tls-proxy', 'nginx')],
                                 [('identity-files', 'nginx', False)]),
                        self.pod(namespace, 'preview-abc', [('sandbox-preview', 'preview'), ('tls-proxy', 'nginx')],
                                 [('private-config', 'nginx', False)])]
            else:
                pods = [self.pod(namespace, 'openshell-0', [('gateway', 'gateway')],
                                 [('trust', 'adapter', False), ('kata-adapter', 'adapter', True)]),
                        self.pod(namespace, 'controller-abc', [('controller', 'adapter')]),
                        self.pod(namespace, 'bootstrap-abc', [('bootstrap', 'gateway')], completed=True)]
            self.objects[(namespace, 'pods', None)] = dict(items=pods)
        proof = mock.patch.object(kube, 'dependency_proof', side_effect=lambda ref: dict(
            root_reference=ref, platform_reference=ref, platform_sha256=ref.rsplit(':', 1)[1], config_digest='sha256:' + 'f' * 64))
        proof.start()
        self.addCleanup(proof.stop)
        run = mock.patch.object(base, 'run', side_effect=self.command)
        run.start()
        self.addCleanup(run.stop)
        cloud = mock.patch.object(kube, 'cloud_logs', return_value=dict(query='scoped', entries=[], raw='[]', errors=[]))
        self.cloud = cloud.start()
        self.addCleanup(cloud.stop)

    def pod(self, namespace, name, containers, initial=(), completed=False):
        def spec(container, image, sidecar=False):
            return dict(name=container, image=self.images[image], **({'restartPolicy': 'Always'} if sidecar else {}))
        def status(container, image, running):
            return dict(name=container, ready=running, restartCount=0, imageID=self.images[image],
                        state=dict(running={}) if running else dict(terminated=dict(exitCode=0)))
        return dict(metadata=dict(name=name, namespace=namespace, uid=str(uuid.uuid4()),
            ownerReferences=[dict(kind='Job' if completed else 'ReplicaSet', name=name + '-owner',
                                  uid=str(uuid.uuid4()), controller=True)]),
            spec=dict(containers=[spec(*row) for row in containers], initContainers=[spec(*row) for row in initial]),
            status=dict(phase='Succeeded' if completed else 'Running',
                containerStatuses=[status(*row, not completed) for row in containers],
                initContainerStatuses=[status(*row[:2], row[2]) for row in initial]))

    def command(self, args, **kwargs):
        self.calls.append(args)
        if args[0] == 'gcloud':
            self.assertIn('--dns-endpoint', args)
            return b''
        namespace = next(arg.split('=', 1)[1] for arg in args if arg.startswith('--namespace='))
        self.assertIn(namespace, [row['name'] for row in self.descriptor['resources']])
        if 'get' in args:
            index = args.index('get')
            name = args[index + 2]
            return json.dumps(self.objects[(namespace, args[index + 1], None if name == '-o=json' else name)]).encode()
        self.assertIn('logs', args)
        return b''

    def snapshot(self):
        return kube.snapshot_cohort(self.descriptor, self.images, self.root)

    def collect(self, snapshot):
        return kube.collect_cohort(self.descriptor, self.images, snapshot, snapshot['started_at'], int(time.time()), self.root)

    def test_operator_image_pin_is_resolved_by_existing_oci_verifier(self):
        raw = b'{"schemaVersion":2}'
        digest = hashlib.sha256(raw).hexdigest()
        reference = 'ghcr.io/fixture/access@sha256:' + digest
        with mock.patch.object(base, 'run', return_value=raw + b'\n'), \
             mock.patch.object(kube, 'oci_proof', return_value={'verified': True}) as resolve:
            # setUp patches dependency_proof, so invoke its original function.
            result = REAL_DEPENDENCY_PROOF(reference)
            self.assertEqual(result, {'verified': True})
            resolve.assert_called_once_with(dict(uri='oci://' + reference, sha256=digest, bytes=len(raw)))
        with mock.patch.object(base, 'run', return_value=b'corrupt'):
            with self.assertRaisesRegex(ValueError, 'differs from its pin'):
                REAL_DEPENDENCY_PROOF(reference)
        with self.assertRaisesRegex(ValueError, 'Invalid dependency'):
            REAL_DEPENDENCY_PROOF('ghcr.io/fixture/access:latest')

    def test_forward_uses_only_owned_services_namespace(self):
        context = dict(release_id=self.release, workflow_run_id='123', release_cohort=self.descriptor)
        cluster = object.__new__(kube.Cluster)
        cluster.context, cluster.prefix, cluster.env = context, ['kubectl'], {}
        namespace = self.descriptor['resources'][0]['name']
        cluster.connection = dict(access_forward=dict(namespace=namespace, service='sandbox-access', port=443))
        self.objects[(namespace, 'service', 'sandbox-access')] = dict(metadata=dict(namespace=namespace, name='sandbox-access'),
            spec=dict(ports=[dict(port=443)]))
        process = mock.Mock()
        process.poll.return_value = None
        with mock.patch.object(kube.subprocess, 'Popen', return_value=process) as launch, \
             mock.patch.object(kube.socket, 'create_connection'):
            tunnel, address = cluster.forward('https://access.example.com')
            self.assertIs(tunnel, process)
            self.assertTrue(address.startswith('127.0.0.1:'))
            self.assertIn('--namespace=' + namespace, launch.call_args.args[0])
            self.assertIn('service/sandbox-access', launch.call_args.args[0])
        self.objects[(namespace, 'namespace', namespace)]['metadata']['uid'] = str(uuid.uuid4())
        with mock.patch.object(kube.subprocess, 'Popen') as launch:
            with self.assertRaisesRegex(ValueError, 'identity or ownership'):
                cluster.forward('https://access.example.com')
            launch.assert_not_called()

    def test_complete_bootstrap_and_running_init_sidecar_are_in_bound_baseline(self):
        snapshot = self.snapshot()
        self.assertEqual(snapshot['dependency_images'], self.images)
        self.assertEqual(len(snapshot['namespaces']), 2)
        containers = [row for namespace in snapshot['namespaces'] for pod in namespace['pods'] for row in pod['containers']]
        self.assertIn('identity-files', [row['name'] for row in containers])
        self.assertIn('bootstrap', [row['name'] for row in containers])
        self.assertIn('kata-adapter', [row['name'] for row in containers])
        results = self.collect(snapshot)
        self.assertTrue(all(not row['logs'] and not row['restarts'] for row in results))
        self.assertTrue(all(row['baseline'] == snapshot for row in results))
        self.assertEqual(self.cloud.call_count, 2)

    def test_optional_broker_requires_both_pins_and_observes_its_runtime(self):
        self.images.update(broker='ghcr.io/fixture/broker@sha256:' + '6' * 64,
                           materializer='ghcr.io/fixture/materializer@sha256:' + '7' * 64)
        namespace = self.descriptor['resources'][0]['name']
        pod = self.pod(namespace, 'cohort-model-broker-abc', [('model-broker', 'broker'), ('tls-proxy', 'nginx')],
                       [('broker-runtime-files', 'materializer', False)])
        self.objects[(namespace, 'pods', None)]['items'].append(pod)
        snapshot = self.snapshot()
        self.assertIn('broker', snapshot['image_proofs'])
        self.assertTrue(all(not row['logs'] for row in self.collect(snapshot)))
        pod['status']['containerStatuses'][0]['restartCount'] = 1
        self.assertTrue(next(row for row in self.collect(snapshot) if row['namespace'] == namespace)['restarts'])
        del self.images['materializer']
        with self.assertRaisesRegex(ValueError, 'broker/materializer'):
            self.snapshot()

    def test_unenrolled_broker_container_cannot_join_the_cohort(self):
        namespace = self.descriptor['resources'][0]['name']
        self.images['broker'] = 'ghcr.io/fixture/broker@sha256:' + '6' * 64
        pod = self.pod(namespace, 'unexpected-broker', [('model-broker', 'broker')])
        self.objects[(namespace, 'pods', None)]['items'].append(pod)
        del self.images['broker']
        with self.assertRaisesRegex(ValueError, 'Unexpected cohort container'):
            self.snapshot()

    def test_normal_runtime_requires_both_pins_and_running_containers(self):
        self.images.update({'standard-gateway': self.images['gateway'], 'credential-relay': self.images['access']})
        namespace = self.descriptor['resources'][1]['name']
        with self.assertRaisesRegex(ValueError, 'coverage is incomplete'):
            self.snapshot()
        pod = self.pod(namespace, 'standard-runtime',
                       [('standard-gateway', 'standard-gateway'), ('credential-relay', 'credential-relay')])
        self.objects[(namespace, 'pods', None)]['items'].append(pod)
        snapshot = self.snapshot()
        self.assertIn('credential-relay', snapshot['image_proofs'])
        pod['spec']['containers'][0]['image'] = self.images['adapter']
        with self.assertRaisesRegex(ValueError, 'differs from its pin'):
            self.snapshot()
        del self.images['credential-relay']
        with self.assertRaisesRegex(ValueError, 'normal runtime pairs'):
            self.snapshot()

    def test_namespace_replacement_wrong_full_owner_and_shared_scope_fail_closed(self):
        row = self.descriptor['resources'][0]
        metadata = self.objects[(row['name'], 'namespace', row['name'])]['metadata']
        for field in ('uid', 'annotations'):
            original = copy.deepcopy(metadata[field])
            metadata[field] = str(uuid.uuid4()) if field == 'uid' else {**original, 'platform.tryhamster.dev/workflow-run': '999'}
            with self.subTest(field=field), self.assertRaisesRegex(ValueError, 'identity or ownership'):
                self.snapshot()
            metadata[field] = original
        row['name'] = 'platform-access'
        with self.assertRaisesRegex(ValueError, 'exact two'):
            self.snapshot()

    def test_image_readiness_init_failure_and_unknown_container_fail_closed(self):
        namespace = self.descriptor['resources'][0]['name']
        pods = self.objects[(namespace, 'pods', None)]['items']
        cases = [(pods[0]['spec']['containers'][0], 'image', self.images['preview']),
                 (pods[0]['status']['containerStatuses'][0], 'ready', False),
                 (pods[1]['status']['initContainerStatuses'][0], 'state', dict(terminated=dict(exitCode=1))),
                 (pods[0]['spec']['containers'][0], 'name', 'unexpected')]
        for row, key, value in cases:
            original = copy.deepcopy(row[key])
            row[key] = value
            with self.subTest(key=key), self.assertRaises(ValueError):
                self.snapshot()
            row[key] = original

    def test_restart_replacement_owner_change_and_errors_cannot_qualify(self):
        snapshot = self.snapshot()
        namespace = self.descriptor['resources'][0]['name']
        pod = self.objects[(namespace, 'pods', None)]['items'][0]
        pod['status']['containerStatuses'][0]['restartCount'] += 1
        pod['metadata']['uid'] = str(uuid.uuid4())
        pod['metadata']['ownerReferences'][0]['uid'] = str(uuid.uuid4())
        self.cloud.return_value = dict(query='scoped', entries=[dict(severity='ERROR')], raw='[]', errors=[])
        result = next(row for row in self.collect(snapshot) if row['namespace'] == namespace)
        self.assertTrue(result['restarts'])
        self.assertIn(dict(pod=pod['metadata']['name'], error='workload_owner_changed'), result['restarts'])
        self.assertTrue(result['logs'])

    def test_baseline_pins_and_interval_must_match_exactly(self):
        snapshot = self.snapshot()
        for changed in ({**snapshot, 'started_at': int(time.time()) + 100},
                        {**snapshot, 'dependency_images': {}}, {**snapshot, 'descriptor': {}}):
            with self.assertRaisesRegex(ValueError, 'baseline'):
                self.collect(changed)
        with self.assertRaisesRegex(ValueError, 'five cohort'):
            kube.snapshot_cohort(self.descriptor, {}, self.root)


if __name__ == '__main__':
    unittest.main()
