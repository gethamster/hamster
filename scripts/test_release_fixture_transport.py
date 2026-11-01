import contextlib
import copy
import hashlib
import io
import json
from pathlib import Path
import subprocess
import tempfile
import time
import unittest
from unittest import mock
import uuid

import release_fixture_transport as transport
import release_preview_fixture as preview


class TransportTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name).resolve()
        release = 'd' * 64
        tenant = 'release-' + release[:20] + '-preview'
        self.context = dict(release_id=release, digest='a' * 64, stage='developer-preview',
            workflow_run_id='123', project_id='test-project-123',
            identity=dict(tenant_id=tenant, operation_id=str(uuid.UUID(bytes=hashlib.sha256(
                f'{release}:123:{tenant}:provision'.encode()).digest()[:16])),
                instance_id='123456', installation_id=str(uuid.uuid4()),
                target='local-linux-x86_64', public_url='https://' + tenant + '.example.com'),
            seed=dict(actor_id=str(uuid.uuid4()), organization_id=str(uuid.uuid4()),
                      conversation_id=str(uuid.uuid4()), project_id='real-conversation-route'))
        self.access = dict(endpoint='https://access.internal.example.com:17321',
            workspace=tenant, workload_template='system-agent', workload_template_version='1',
            sandbox_image='registry.example/guest@sha256:' + 'b' * 64,
            ca_pem='-----BEGIN CERTIFICATE-----\npublic-only\n-----END CERTIFICATE-----')
        self.expires = int(time.time()) + 3600

    def test_scope_rejects_customer_wrong_operation_and_missing_project(self):
        expected = transport.scope(self.context, self.expires, 'native-r7')
        self.assertEqual(expected['release_id'], 'native-r7')
        for change in ('tenant', 'operation', 'project'):
            context = copy.deepcopy(self.context)
            if change == 'tenant':
                context['identity']['tenant_id'] = 'customer'
            elif change == 'operation':
                context['identity']['operation_id'] = str(uuid.uuid4())
            else:
                context['seed']['project_id'] = None
            with self.assertRaises(ValueError):
                transport.scope(context, self.expires, 'native-r7')

    def test_general_requires_explicit_baseline_repair(self):
        context = dict(self.context, stage='general-release')
        with self.assertRaises(ValueError):
            transport.scope(context, self.expires, 'native-r7')
        context['purpose'] = 'baseline_repair'
        self.assertEqual(transport.scope(context, self.expires, 'native-r7')['purpose'], 'baseline_repair')
        config = transport.fixture_config(context, self.access, self.root, self.expires)
        preview.configuration(config, time.time())

    def test_instance_lookup_is_exact_and_checks_release_labels(self):
        instance = dict(id='123456', status='RUNNING', name='test-vm',
                        zone='projects/test-project-123/zones/us-central1-a',
                        labels={'tenant-id': self.context['identity']['tenant_id'], 'managed-by': 'oss-platform'})
        with mock.patch.object(transport, 'run', return_value=json.dumps([instance]).encode()) as run:
            self.assertEqual(transport.resolve_instance(self.context), ('test-vm', 'us-central1-a'))
            self.assertIn('--filter=id=123456', run.call_args.args[0])
            self.assertIn('--project=test-project-123', run.call_args.args[0])
            instance['labels']['tenant-id'] = 'customer'
            run.return_value = json.dumps([instance]).encode()
            with self.assertRaises(ValueError):
                transport.resolve_instance(self.context)

    def test_upload_runs_reviewed_root_helper_without_secrets_in_arguments(self):
        calls = []
        with mock.patch.object(transport, 'resolve_instance', return_value=('test-vm', 'us-central1-a')):
            guest = transport.Guest(self.context, self.root, None)
        guest.ssh = lambda command, timeout=180: calls.append(command) or b''
        expected = transport.scope(self.context, self.expires, 'native-r7')
        with mock.patch.object(transport, 'run', side_effect=lambda command: calls.append(command) or b''):
            guest.install(expected, self.root)
            guest.cleanup()
        self.assertEqual(preview.private_json(self.root / 'expected.json')['release_id'], 'native-r7')
        commands = repr(calls)
        self.assertIn('sha256sum --check --status', commands)
        self.assertIn('sudo -n install -m 600 -o root -g root', commands)
        self.assertIn('/.owner', commands)
        self.assertIn('rmdir', commands)
        self.assertNotIn('access_token', commands)

    def run_prepare(self, failure=None, refresh=False):
        test = self
        events = []

        class Guest:
            def __init__(self, context, temporary, key):
                self.temporary = temporary

            def install(self, expected, temporary):
                events.append('install')
                test.assertEqual(expected['release_id'], 'native-r7')

            def token(self):
                events.append('token')
                if failure == 'token':
                    raise ValueError('unavailable')
                return dict(access_token='secret-only-in-temporary-file', expires_at=int(time.time()) + 240,
                            access=test.access)

            def tunnel(self, endpoint):
                events.append('tunnel')
                return mock.Mock(poll=lambda: None), '127.0.0.1:43111'

            def cleanup(self):
                events.append('cleanup')

        class Process:
            returncode = None

            def __init__(self, command, **kwargs):
                test.assertNotIn('secret-only-in-temporary-file', repr(command))
                config = preview.private_json(Path(command[-2]))
                test.assertEqual(config['connect_address'], '127.0.0.1:43111')
                test.assertEqual(config['endpoint'], test.access['endpoint'])
                durable = {**preview.intent(config), 'phase': 'ready', 'sandbox_id': str(uuid.uuid4())}
                preview.save(Path(command[-1]), durable)
                self.stdout = io.BytesIO(json.dumps({key: durable[key] for key in
                    ('conversation_id', 'sandbox_name', 'sandbox_id', 'create_request_id', 'port', 'body_marker')}).encode())
                self.waits = 0

            def poll(self):
                return self.returncode

            def wait(self, timeout):
                self.waits += 1
                if refresh and self.waits == 1:
                    raise subprocess.TimeoutExpired('fixture', timeout)
                self.returncode = 1 if failure == 'fixture' else 0
                return self.returncode

        with mock.patch.object(transport, 'Guest', Guest), mock.patch.object(transport.subprocess, 'Popen', Process), \
             mock.patch.object(transport, 'stop', side_effect=lambda _: events.append('stop')):
            if failure:
                with self.assertRaises((ValueError, RuntimeError)):
                    transport.prepare(self.context, self.root, self.expires, native_release_id='native-r7')
            else:
                result = transport.prepare(self.context, self.root, self.expires, native_release_id='native-r7')
                self.assertEqual(result['conversation_id'], self.context['seed']['conversation_id'])
        self.assertEqual(events[-1], 'cleanup')
        for path in self.root.iterdir():
            self.assertFalse(path.is_dir(), 'Temporary credential directory was not removed')
            self.assertNotIn('secret-only-in-temporary-file', path.read_text())
        return events

    def test_prepare_refreshes_short_tokens_and_retains_only_identity_receipt(self):
        events = self.run_prepare(refresh=True)
        self.assertEqual(events.count('token'), 2)

    def test_prepare_cleans_remote_and_local_state_on_identity_or_fixture_failure(self):
        for failure in ('token', 'fixture'):
            with self.subTest(failure=failure):
                self.run_prepare(failure=failure)

    def test_loopback_tunnel_keeps_original_tls_authority_and_stable_intent(self):
        config = transport.fixture_config(self.context, self.access, self.root, self.expires)
        first = preview.intent(config)
        forwarded = {**config, 'connect_address': '127.0.0.1:41234'}
        preview.configuration(forwarded, time.time())
        self.assertEqual(first, preview.intent(forwarded))
        with self.assertRaises(ValueError):
            preview.configuration({**config, 'connect_address': 'other.example:443'}, time.time())
        options = {}
        channel = mock.MagicMock()
        fake_grpc = mock.Mock(secure_channel=mock.Mock(return_value=channel))
        fake_grpc.ssl_channel_credentials.return_value = 'verified-ca'
        (self.root / 'access.pem').write_text(self.access['ca_pem'])
        preview.save(self.root / 'config.json', forwarded)
        result = dict(conversation_id='id', sandbox_name='name', sandbox_id='uuid', create_request_id='op', port=8080, body_marker='marker')
        @contextlib.contextmanager
        def protocol():
            yield mock.Mock(), mock.Mock()
        with mock.patch.dict('sys.modules', {'grpc': fake_grpc}), mock.patch.object(preview, 'protocol', protocol), \
             mock.patch.object(preview, 'seed', return_value=result), mock.patch.object(preview.sys, 'argv',
                 ['fixture', str(self.root / 'config.json'), str(self.root / 'state.json')]), \
             contextlib.redirect_stdout(io.StringIO()):
            preview.main()
        call = fake_grpc.secure_channel.call_args
        self.assertEqual(call.args[0], '127.0.0.1:41234')
        self.assertIn(('grpc.ssl_target_name_override', 'access.internal.example.com'), call.kwargs['options'])
        self.assertIn(('grpc.default_authority', 'access.internal.example.com:17321'), call.kwargs['options'])


if __name__ == '__main__':
    unittest.main()
