import base64
import copy
import importlib.util
import json
from pathlib import Path
import tempfile
import subprocess
import unittest
from unittest.mock import patch

SPEC = importlib.util.spec_from_file_location('fixture_identity', Path(__file__).with_name('release_fixture_identity.py'))
identity = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(identity)


def encoded(value):
    if isinstance(value, dict):
        value = json.dumps(value, separators=(',', ':')).encode()
    return base64.urlsafe_b64encode(value).rstrip(b'=').decode()


class IdentityTests(unittest.TestCase):
    def test_oidc_get_and_post_identify_the_qualification_client(self):
        http = identity.Http()
        class Response:
            status = 200
            def __enter__(self):
                return self
            def __exit__(self, *_):
                pass
            def read(self, size):
                self_size = identity.MAX_RESPONSE + 1
                self_test.assertEqual(size, self_size)
                return b'{"ok":true}'
        self_test = self
        with patch.object(http.opener, 'open', return_value=Response()) as opened:
            self.assertEqual(http.json('https://tenant.example.com/.well-known/openid-configuration'), {'ok': True})
            self.assertEqual(http.json('https://tenant.example.com/token', {'grant_type': 'client_credentials'},
                                       ('runtime', 'private-secret')), {'ok': True})
        for call in opened.call_args_list:
            request = call.args[0]
            self.assertEqual(request.get_header('User-agent'), 'System-Release-Qualification/1.0')
            self.assertEqual(request.get_header('Accept'), 'application/json')
            self.assertEqual(call.kwargs, {'timeout': 5})
        get, post = [call.args[0] for call in opened.call_args_list]
        self.assertIsNone(get.data)
        self.assertFalse(get.has_header('Authorization'))
        self.assertEqual(post.get_header('Content-type'), 'application/x-www-form-urlencoded')
        self.assertEqual(post.data, b'grant_type=client_credentials')
        self.assertEqual(post.get_header('Authorization'), 'Basic ' + base64.b64encode(b'runtime:private-secret').decode())

    def setUp(self):
        # macOS ships LibreSSL; production Ubuntu and Linux CI use /usr/bin/openssl.
        openssl = Path('/opt/homebrew/opt/openssl@3/bin/openssl')
        if openssl.is_file():
            patcher = patch.object(identity, 'OPENSSL', str(openssl))
            patcher.start()
            self.addCleanup(patcher.stop)
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)
        self.key = self.new_key('key')
        self.config = dict(issuer='https://tenant.example.com', subject='runtime', audience='project',
                           client_id='runtime@tenant', client_secret_file='/state/runtime-secret',
                           introspection_client_id='api', introspection_client_secret_file='/state/api-secret',
                           scopes=['openid', 'project:aud'], max_lifetime_seconds=300)
        self.claims = dict(iss=self.config['issuer'], sub='runtime', aud=['project'], iat=1000,
                           exp=1300, jti='token-1')
        self.keys = {'keys': [dict(kid='key-1', kty='OKP', crv='Ed25519', alg='EdDSA', use='sig',
                                  x=encoded(subprocess.check_output([identity.OPENSSL, 'pkey', '-in', str(self.key), '-pubout', '-outform', 'DER'])[-32:]))]}

    def new_key(self, name):
        path = self.root / name
        subprocess.run([identity.OPENSSL, 'genpkey', '-algorithm', 'ED25519', '-out', str(path)], check=True, capture_output=True)
        path.chmod(0o600)
        return path

    def token(self, claims=None, header=None, key=None):
        data = encoded(header or {'alg': 'EdDSA', 'kid': 'key-1'}) + '.' + encoded(claims or self.claims)
        message = self.root / 'message'
        message.write_bytes(data.encode())
        signature = subprocess.check_output([identity.OPENSSL, 'pkeyutl', '-sign', '-inkey', str(key or self.key), '-rawin', '-in', str(message)])
        return data + '.' + encoded(signature)

    def http(self, **changes):
        test = self
        class FakeHttp:
            calls = []
            def json(self, url, form=None, client=None):
                self.calls.append((url, form, client))
                if url.endswith('/.well-known/openid-configuration'):
                    return dict(issuer=test.config['issuer'], token_endpoint=changes.get('token_endpoint', test.config['issuer'] + '/token'),
                                introspection_endpoint=test.config['issuer'] + '/introspect', jwks_uri=test.config['issuer'] + '/keys')
                if url.endswith('/keys'):
                    return test.keys
                if url.endswith('/token'):
                    test.assertEqual(form, {'grant_type': 'client_credentials', 'scope': 'openid project:aud'})
                    test.assertEqual(client, ('runtime@tenant', 'runtime-private'))
                    return dict(access_token=changes.get('token', test.token()), token_type='Bearer', scope=changes.get('scope', 'openid project:aud'))
                if url.endswith('/introspect'):
                    test.assertEqual(client, ('api', 'api-private'))
                    return dict(active=changes.get('active', True), sub=changes.get('sub', 'runtime'))
                test.fail('Unexpected network request')
        return FakeHttp()

    def secrets(self, path):
        return {'/state/runtime-secret': b'runtime-private', '/state/api-secret': b'api-private'}[path]

    def test_existing_service_grant_and_live_introspection_return_only_bounded_token(self):
        http = self.http()
        result = identity.mint(self.config, self.secrets, lambda: 1001, http)
        self.assertEqual(set(result), {'access_token', 'expires_at'})
        self.assertEqual(result['expires_at'], 1300)
        self.assertEqual(len(http.calls), 4)
        self.assertNotIn('runtime-private', json.dumps(result))
        self.assertNotIn('api-private', json.dumps(result))

    def test_revoked_changed_or_expanded_authority_is_rejected(self):
        for changes in ({'active': False}, {'sub': 'another-runtime'}, {'scope': 'admin'},
                        {'token_endpoint': 'https://attacker.example.com/token'}):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                identity.mint(self.config, self.secrets, lambda: 1001, self.http(**changes))

    def test_jwt_signature_subject_audience_and_exact_lifetime_are_verified(self):
        variants = [('sub', 'other'), ('iss', 'https://other.example.com'), ('aud', ['other']),
                    ('iat', 1002), ('exp', 1400), ('exp', 1000), ('nbf', 1002), ('jti', '')]
        for field, value in variants:
            with self.subTest(field=field, value=value), self.assertRaises(ValueError):
                identity.verify_token(self.token({**self.claims, field: value}), self.keys, self.config, 1001)
        with self.assertRaises(Exception):
            identity.verify_token(self.token(key=self.new_key('other')), self.keys, self.config, 1001)
        with self.assertRaises(ValueError):
            identity.verify_token(self.token(header={'alg': 'HS256', 'kid': 'key-1'}), self.keys, self.config, 1001)
        with self.assertRaises(ValueError):
            identity.verify_token(self.token(), {'keys': self.keys['keys'] * 2}, self.config, 1001)

    def test_origin_and_redirects_preserve_existing_tls_contract(self):
        self.assertEqual(identity.origin('http://127.0.0.1:1234'), ('http', '127.0.0.1', 1234))
        for value in ('http://private.example.com', 'https://user:password@tenant.example.com',
                      'https://tenant.example.com/path', 'https://tenant.example.com/?credential=bad'):
            with self.subTest(value=value), self.assertRaises(ValueError):
                identity.origin(value)
        with self.assertRaises(ValueError):
            identity.NoRedirect().redirect_request(None, None, 302, '', {}, 'https://other.example.com')

    def test_private_local_files_reject_links_modes_and_duplicate_json(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary).resolve() / 'identity.json'
            path.write_text('{"a":1}')
            path.chmod(0o600)
            self.assertEqual(identity.read_json(path, owners={path.stat().st_uid}), {'a': 1})
            path.chmod(0o644)
            with self.assertRaises(ValueError):
                identity.read_json(path, owners={path.stat().st_uid})
            path.chmod(0o600)
            link = path.with_name('link')
            link.symlink_to(path)
            with self.assertRaises(ValueError):
                identity.read_json(link, owners={path.stat().st_uid})
            path.write_text('{"a":1,"a":2}')
            with self.assertRaises(ValueError):
                identity.read_json(path, owners={path.stat().st_uid})

    def test_host_identity_release_track_and_health_are_all_bound(self):
        expected = dict(schema_version=1, tenant_id='release-test', instance_id='12345',
                        installation_id='01234567-1234-4234-8234-012345678901', stage='early-release',
                        manifest_digest='a' * 64, release_id='native-v1')
        host = dict(tenant_id=expected['tenant_id'])
        selection = dict(track='early-release', pins={}, current=dict(track='early-release',
                         manifest_digest='a' * 64, release_id='native-v1'))
        health = dict(tenant_id=expected['tenant_id'], installation_id=expected['installation_id'],
                      healthy=True, services={'studio': {'healthy': True}})
        identity.verified_host(expected, host, selection, expected['installation_id'], '12345', health)
        with self.assertRaises(ValueError):
            identity.expected_identity({**expected, 'stage': 'general-release'})
        identity.expected_identity({**expected, 'stage': 'general-release', 'purpose': 'baseline_repair'})
        for changed_host, changed_selection, installed, instance, changed_health in [
            ({**host, 'general_release_only': True}, selection, expected['installation_id'], '12345', health),
            ({'tenant_id': 'customer'}, selection, expected['installation_id'], '12345', health),
            (host, {**selection, 'track': 'general-release'}, expected['installation_id'], '12345', health),
            (host, {**selection, 'current': {**selection['current'], 'manifest_digest': 'b' * 64}}, expected['installation_id'], '12345', health),
            (host, {**selection, 'pins': {'studio': 'old'}}, expected['installation_id'], '12345', health),
            (host, selection, expected['installation_id'], '99999', health),
            (host, selection, 'other-installation', '12345', health),
            (host, selection, expected['installation_id'], '12345', {**health, 'healthy': False}),
        ]:
            with self.subTest(instance=instance), self.assertRaises(ValueError):
                identity.verified_host(expected, changed_host, changed_selection, installed, instance, changed_health)

    def test_failure_output_never_exposes_renewable_credentials(self):
        with patch.object(identity.sys, 'argv', ['helper']), patch.object(identity.sys, 'stderr') as errors:
            with self.assertRaises(SystemExit):
                identity.main()
            errors.write.assert_any_call('Release fixture identity unavailable')


if __name__ == '__main__':
    unittest.main()
