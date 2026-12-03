#!/usr/bin/env python3
"""A release payload that carries a secret is refused; user names and home paths pass.

Every credential here is fake: built at run time from a hash of a fixed phrase, in the
shape of the real format, so no real or complete token is written in this file.
"""
import base64
import gzip
import hashlib
import importlib.util
import io
import json
from pathlib import Path
import string
import tarfile
import tempfile
import unittest
import unittest.mock

spec = importlib.util.spec_from_file_location('payload_privacy', Path(__file__).with_name('payload_privacy.py'))
privacy = importlib.util.module_from_spec(spec)
spec.loader.exec_module(privacy)

ALPHANUMERIC = string.ascii_letters + string.digits


def fake(length, alphabet=ALPHANUMERIC, seed='not a real credential'):
    """Deterministic characters that look random but name no real account."""
    digest, counter = b'', 0
    while len(digest) < length:
        digest += hashlib.sha256(f'{seed}:{counter}'.encode()).digest()
        counter += 1
    return ''.join(alphabet[byte % len(alphabet)] for byte in digest[:length])


def b64url(value):
    return base64.urlsafe_b64encode(json.dumps(value).encode()).rstrip(b'=').decode()


FAKE_KEY = ('-----BEGIN ' + 'PRIVATE KEY-----\n'
            + base64.b64encode(hashlib.sha512(b'fake key material').digest() * 3).decode()[:64] + '\n'
            + '-----END ' + 'PRIVATE KEY-----\n')
FAKE = {
    'private-key': FAKE_KEY,
    'aws-key': 'AK' + 'IA' + fake(16, string.ascii_uppercase + string.digits),
    'github-token': 'gh' + 'p_' + fake(36),
    'slack-token': 'xo' + 'xb-' + fake(11, string.digits) + '-' + fake(24),
    'api-key': 'sk-' + 'or-v1-' + fake(64, '0123456789abcdef'),
    'google-key': 'AI' + 'za' + fake(35),
    'jwt': b64url({'alg': 'HS256'}) + '.' + b64url({'sub': 'fake-user', 'exp': 1}) + '.' + fake(43),
    'url-credential': 'postgres://svc:' + fake(20) + '@db.internal.invalid/app',
    'password': 'password = "' + fake(20) + '"',
    'service-account-key': '{"type": "service_account", "private_key_id": "' + fake(40, '0123456789abcdef') + '"}',
}


def tar_bytes(files, compress=False):
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode='w:gz' if compress else 'w') as tar:
        for name, data in files.items():
            info = tarfile.TarInfo(name)
            info.size = len(data)
            tar.addfile(info, io.BytesIO(data))
    return buffer.getvalue()


class ScanTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)

    def archive(self, files):
        path = self.root / 'payload.tar.gz'
        path.write_bytes(tar_bytes({name: data.encode() if isinstance(data, str) else data
                                    for name, data in files.items()}, compress=True))
        return path

    def test_each_kind_of_fake_secret_is_refused_without_printing_it(self):
        for kind, value in FAKE.items():
            with self.subTest(kind=kind):
                path = self.archive({'etc/config': '\x00binary ' + value + ' \x00'})
                findings = privacy.scan(path, 'studio', allow={})
                self.assertEqual([(item['path'], item['kind']) for item in findings], [('etc/config', kind)])
                secret = value if kind not in ('password', 'url-credential', 'service-account-key') else fake(20)
                self.assertNotIn(secret[-12:], json.dumps(findings))

    def test_user_names_home_and_build_paths_pass(self):
        path = self.archive({
            'bin/studio': b'\xcf\xfa\xed\xfe panic at /Users/someone/.cargo/registry/src/lib.rs',
            'lib/pkgconfig/libpq.pc': b'prefix=/private/var/folders/xy/build/out\nbuilt by someone\n',
            'share/notes.txt': b'built in /home/someone/work by someone@laptop',
        })
        self.assertEqual(privacy.scan(path, 'studio', allow={}), [])

    def test_placeholders_and_test_fixtures_pass(self):
        path = self.archive({
            'docs/aws.md': 'AK' + 'IAIOSFODNN7EXAMPLE and AK' + 'IAXXXXXXXXXXXXXXXX',
            'docs/db.md': 'postgres://user:password@localhost/db and https://admin:' + fake(20) + '@example.com/',
            'docs/conf.md': 'password = "${DATABASE_PASSWORD}"\nsecret: "your-secret-here-123"\napi_key = "changeme12345"\n'
                            "password: '" + base64.b64encode(b'not actually a password').decode() + "'",
            'docs/jwt.md': 'eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4gRG9lIiwiaWF0'
                           'IjoxNTE2MjM5MDIyfQ.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c',
            'bin/openssl': b'\x00-----BEGIN PRIVATE KEY-----\x00%s\x00',
            'src/crypto/tls/testdata/key.pem': FAKE_KEY,
            'lib/node_modules/x/test/fixture.js': FAKE['github-token'],
            'src/crypto/x509/x509_test.go': FAKE_KEY,
            'app/src/tests.rs': FAKE['password'],
            'app/packages/api/src/fixtures.ts': FAKE['password'],
            'vendor/store/src/credential.rs': 'fn sign() {}\n#[cfg(test)]\nmod tests {\n' + FAKE['password'] + '\n}\n',
        })
        self.assertEqual(privacy.scan(path, 'go', allow={}), [])

    def test_rust_source_before_its_test_module_is_still_read(self):
        path = self.archive({'src/config.rs': 'const ' + FAKE['password'] + ';\n#[cfg(test)]\nmod tests {}\n'})
        self.assertEqual([item['kind'] for item in privacy.scan(path, 'agent', allow={})], ['password'])

    def test_binaries_and_nested_layers_are_read(self):
        layer = tar_bytes({'usr/bin/tool': b'\x7fELF\x00\x00' + FAKE['github-token'].encode()}, compress=True)
        image = tar_bytes({'blobs/sha256/' + 'a' * 64: layer, 'index.json': b'{}'})
        path = self.archive({'images/thread.tar.gz': gzip.compress(image), 'README': 'nothing to see'})
        self.assertEqual([item['path'] for item in privacy.scan(path, 'sandbox-images', allow={})],
                         ['images/thread.tar.gz!blobs/sha256/' + 'a' * 64 + '!usr/bin/tool'])

    def test_the_allow_list_covers_only_its_component_path_and_kinds(self):
        path = self.archive({'app/node_modules/x/index.js': FAKE['google-key'] + ' ' + FAKE['aws-key'],
                             'bin/server': FAKE['google-key']})
        allow = {'clickstack': [('app/node_modules/*', frozenset({'google-key'}))]}
        found = {(item['path'], item['kind']) for item in privacy.scan(path, 'clickstack', allow=allow)}
        self.assertEqual(found, {('app/node_modules/x/index.js', 'aws-key'), ('bin/server', 'google-key')})
        self.assertEqual(len(privacy.scan(path, 'studio', allow=allow)), 3)

    def test_a_match_split_across_read_chunks_is_found(self):
        data = b'x' * (privacy.CHUNK - 10) + b' ' + FAKE['github-token'].encode() + b' ' + b'y' * 10
        path = self.archive({'bin/large': data})
        self.assertEqual([item['kind'] for item in privacy.scan(path, 'studio', allow={})], ['github-token'])

    def test_an_unpacked_directory_is_scanned_like_its_archive(self):
        payload = self.root / 'payload'
        (payload / 'bin').mkdir(parents=True)
        (payload / 'bin/agent').write_bytes(b'\x00' + FAKE['api-key'].encode())
        (payload / 'bin/other').write_bytes(b'\x00/Users/builder/.cargo/x')
        self.assertEqual([item['path'] for item in privacy.scan(payload, 'agent', allow={})], ['bin/agent'])

    def test_the_checked_in_allow_list_is_explicit(self):
        allowed = privacy.load_allow()
        self.assertNotIn('studio', allowed)
        self.assertNotIn('agent', allowed)
        for bad in ({'schema_version': 2, 'entries': [{'component': 'go', 'path': '*', 'kinds': ['home-path'], 'reason': 'x'}]},
                    {'schema_version': 2, 'entries': [{'component': 'go', 'path': '*', 'kinds': ['jwt']}]},
                    {'schema_version': 1, 'entries': []}):
            file = self.root / 'allow.json'
            file.write_text(json.dumps(bad))
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                privacy.load_allow(file)

    def test_the_command_exits_1_for_a_secret_and_0_for_a_home_path(self):
        output = io.StringIO()
        with unittest.mock.patch('sys.stdout', output):
            self.assertEqual(privacy.main(['--component', 'agent', '--archive',
                                           str(self.archive({'bin/agent': FAKE['private-key']}))]), 1)
            self.assertEqual(privacy.main(['--component', 'agent', '--archive',
                                           str(self.archive({'bin/agent': b'\x00/Users/someone/.cargo/x someone'}))]), 0)
        self.assertIn('agent: bin/agent carries a private key: BEGIN PRIVATE KEY', output.getvalue())
        self.assertIn('agent: clean', output.getvalue())


if __name__ == '__main__':
    unittest.main()
