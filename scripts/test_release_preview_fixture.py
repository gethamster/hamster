import copy
import hashlib
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest
import uuid

SPEC = importlib.util.spec_from_file_location('fixture', Path(__file__).with_name('release_preview_fixture.py'))
fixture = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(fixture)


class Stream:
    def __init__(self, values):
        self.values = values
        self.cancelled = False

    def __iter__(self):
        return iter(self.values)

    def cancel(self):
        self.cancelled = True


class MetadataTests(unittest.TestCase):
    def test_request_id_binds_the_routable_name_and_remains_stable_for_retries(self):
        config = {'release_id': 'candidate', 'conversation_id': str(uuid.uuid4()),
                  'bearer_file': '/private/token', 'ca_file': '/private/ca'}
        scope = {key: value for key, value in config.items() if key not in ('bearer_file', 'ca_file')}
        digest = hashlib.sha256(json.dumps(scope, sort_keys=True).encode()).hexdigest()
        record = fixture.intent(config)
        self.assertEqual(record['sandbox_name'], 's' + digest[:18])
        self.assertEqual(len(record['sandbox_name']), 19)
        request_digest = hashlib.sha256(json.dumps(
            {'scope': scope, 'sandbox_name': record['sandbox_name']}, sort_keys=True).encode()).hexdigest()
        old_name_digest = hashlib.sha256(json.dumps(
            {'scope': scope, 'sandbox_name': 'release-' + digest[:24]}, sort_keys=True).encode()).hexdigest()
        self.assertEqual(record['create_request_id'], str(uuid.UUID(request_digest[:32])))
        self.assertNotEqual(record['create_request_id'], str(uuid.UUID(digest[:32])))
        self.assertNotEqual(record['create_request_id'], str(uuid.UUID(old_name_digest[:32])))
        self.assertEqual(fixture.intent(config), record)
        self.assertEqual(fixture.intent(dict(config, bearer_file='/other/token', ca_file='/other/ca')), record)

    def test_studio_project_identity_is_not_sent_as_optional_backend_route(self):
        with tempfile.TemporaryDirectory() as directory:
            token = Path(directory).resolve() / 'token.json'
            fixture.save(token, {'access_token': 'private-test-token', 'expires_at': 1200})
            config = dict(bearer_file=str(token), actor_id=str(uuid.uuid4()),
                          organization_id=str(uuid.uuid4()), conversation_id=str(uuid.uuid4()),
                          project_id=str(uuid.uuid4()))
            original = copy.deepcopy(config)
            operation = str(uuid.uuid4())
            self.assertEqual(dict(fixture.metadata(config, operation, 1000)), {
                'authorization': 'Bearer private-test-token',
                'x-studio-actor-id': config['actor_id'],
                'x-studio-organization-id': config['organization_id'],
                'x-studio-conversation-id': config['conversation_id'],
                'x-studio-operation-id': operation,
            })
            self.assertEqual(config, original)


class FixtureTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.protocol = fixture.protocol()
        cls.messages, _ = cls.protocol.__enter__()

    @classmethod
    def tearDownClass(cls):
        cls.protocol.__exit__(None, None, None)

    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name).resolve()
        self.config = dict(schema_version=1, release_id='candidate-1', manifest_digest='a' * 64,
            workflow_run_id='123:1', stage='developer-preview', tenant_id='release-owned',
            actor_id=str(uuid.uuid4()), organization_id=str(uuid.uuid4()),
            conversation_id=str(uuid.uuid4()), project_id='project-route',
            endpoint='https://127.0.0.1:17321', ca_file=str(self.root / 'ca.pem'),
            bearer_file=str(self.root / 'token.json'), workspace='release-owned',
            workload_template='system-agent', workload_template_version='1',
            sandbox_image='registry.example/guest@sha256:' + 'b' * 64, expires_at=2000)
        fixture.save(self.config['bearer_file'], {'access_token': 'private-test-token', 'expires_at': 1200})
        self.state = self.root / 'state.json'

    def stub(self, fault=None):
        test = self
        messages = self.messages

        class Stub:
            creates = 0
            gets = 0

            def __init__(self):
                self.record = fixture.intent(test.config)
                self.sandbox = messages.Sandbox(metadata=dict(id=str(uuid.uuid4()),
                    name=self.record['sandbox_name'], workspace=test.config['workspace'],
                    labels={'system.horde.sh/conversation': test.config['conversation_id']}),
                    spec=dict(template=dict(image=test.config['sandbox_image']),
                              policy=dict(version=1), command=list(fixture.request(messages, test.config, self.record).spec.command)),
                    created_from_workload_template=dict(name='system-agent', resource_version='1'),
                    status=dict(phase=messages.SANDBOX_PHASE_READY))
                self.fail_once = fault == 'unknown-create'

            def CreateSandbox(self, request, metadata, timeout):
                self.creates += 1
                test.assertEqual(fixture.private_json(test.state)['phase'], 'creating')
                test.assertEqual(request.request_id, self.record['create_request_id'])
                test.assertEqual(request.workspace_scope.workspace, test.config['tenant_id'])
                test.assertEqual(dict(metadata)['x-studio-conversation-id'], test.config['conversation_id'])
                if self.fail_once:
                    self.fail_once = False
                    raise TimeoutError('unknown committed result')
                return messages.SandboxResponse(sandbox=self.sandbox)

            def GetSandbox(self, request, metadata, timeout):
                self.gets += 1
                return messages.SandboxResponse(sandbox=self.sandbox)

            def ForwardTcp(self, frames, metadata, timeout):
                frames = list(frames)
                test.assertEqual(frames[0].init.tcp.host, '127.0.0.1')
                test.assertEqual(dict(metadata)['x-openshell-sandbox-id'], self.sandbox.metadata.id)
                body = self.record['body_marker'].encode() if fault != 'wrong-http' else b'wrong-marker'
                self.stream = Stream([messages.TcpForwardFrame(data=b'HTTP/1.0 200 OK\r\n\r\n' + body)])
                return self.stream

        return Stub()

    def seed(self, stub):
        return fixture.seed(self.config, self.state, self.messages, stub, now=lambda: 1000,
                            sleep=lambda _: self.fail('unexpected readiness delay'))

    def test_wire_create_intent_http_proof_and_resume_without_duplicate(self):
        stub = self.stub()
        result = self.seed(stub)
        self.assertEqual(result['phase'], 'ready')
        self.assertEqual(self.seed(stub), result)
        self.assertEqual(stub.creates, 1)
        self.assertTrue(stub.stream.cancelled)
        self.assertNotIn('private-test-token', self.state.read_text())

    def test_unknown_creation_resumes_exact_request(self):
        stub = self.stub('unknown-create')
        with self.assertRaises(TimeoutError):
            self.seed(stub)
        first = fixture.private_json(self.state)
        result = self.seed(stub)
        self.assertEqual(first['create_request_id'], result['create_request_id'])
        self.assertEqual(stub.creates, 2)

    def test_rejects_changed_intent_and_replaced_sandbox(self):
        stub = self.stub()
        self.seed(stub)
        changed = copy.deepcopy(self.config)
        changed['conversation_id'] = str(uuid.uuid4())
        with self.assertRaisesRegex(ValueError, 'intent changed'):
            fixture.seed(changed, self.state, self.messages, stub, now=lambda: 1000)
        stub.sandbox.metadata.id = str(uuid.uuid4())
        with self.assertRaisesRegex(ValueError, 'replaced'):
            self.seed(stub)
        self.assertEqual(stub.creates, 1)

    def test_rejects_foreign_provenance_and_failed_http(self):
        for field in ('workspace', 'image', 'template', 'command'):
            stub = self.stub()
            if field == 'workspace':
                stub.sandbox.metadata.workspace = 'another-tenant'
            elif field == 'image':
                stub.sandbox.spec.template.image = 'foreign'
            elif field == 'template':
                stub.sandbox.created_from_workload_template.resource_version = '2'
            else:
                stub.sandbox.spec.command.append('unexpected')
            with self.assertRaises(ValueError):
                self.seed(stub)
        stub = self.stub('wrong-http')
        with self.assertRaisesRegex(ValueError, 'marker'):
            self.seed(stub)
        self.assertNotEqual(fixture.private_json(self.state)['phase'], 'ready')

    def test_private_inputs_and_lifetime_are_enforced_before_rpc(self):
        fixture.configuration(self.config, 1000)
        for key, value in [('workspace', 'foreign'), ('endpoint', 'http://127.0.0.1'),
                           ('expires_at', 9000), ('manifest_digest', 'not-a-digest')]:
            with self.assertRaises(ValueError):
                fixture.configuration({**self.config, key: value}, 1000)
        Path(self.config['bearer_file']).chmod(0o644)
        with self.assertRaisesRegex(ValueError, 'owner-only'):
            fixture.metadata(self.config, str(uuid.uuid4()), 1000)
        Path(self.config['bearer_file']).chmod(0o600)
        with self.assertRaisesRegex(ValueError, 'expired'):
            fixture.metadata(self.config, str(uuid.uuid4()), 1200)
        linked = self.root / 'linked.json'
        linked.symlink_to(self.config['bearer_file'])
        with self.assertRaisesRegex(ValueError, 'Linked'):
            fixture.private_json(linked)


if __name__ == '__main__':
    unittest.main()
