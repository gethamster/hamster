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


if __name__ == '__main__':
    unittest.main()
