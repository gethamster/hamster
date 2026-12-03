#!/usr/bin/env python3
"""A release payload that names its builder is refused, binaries and nested archives included."""
import gzip
import importlib.util
import io
import json
from pathlib import Path
import sys
import tarfile
import tempfile
import unittest
import unittest.mock

spec = importlib.util.spec_from_file_location('payload_privacy', Path(__file__).with_name('payload_privacy.py'))
privacy = importlib.util.module_from_spec(spec)
spec.loader.exec_module(privacy)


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
        path.write_bytes(tar_bytes(files, compress=True))
        return path

    def test_binaries_and_nested_layers_are_read(self):
        layer = tar_bytes({'usr/bin/tool': b'\x7fELF\x00\x00panic at /Users/builder/.cargo/registry/x.rs'}, compress=True)
        image = tar_bytes({'blobs/sha256/' + 'a' * 64: layer, 'index.json': b'{}'})
        path = self.archive({
            'bin/studio': b'\xcf\xfa\xed\xfe\x00\x00 /home/ci/.cargo/registry/src/lib.rs',
            'share/notes.txt.gz': gzip.compress(b'built in /Users/someone/work'),
            'images/thread.tar.gz': gzip.compress(image),
            'README': b'nothing to see',
        })
        found = {(item['path'], item['match']) for item in privacy.scan(path, 'studio', allow={})}
        self.assertEqual(found, {
            ('bin/studio', '/home/ci/'),
            ('share/notes.txt.gz', '/Users/someone/'),
            ('images/thread.tar.gz!blobs/sha256/' + 'a' * 64 + '!usr/bin/tool', '/Users/builder/'),
        })

    def test_build_folders_and_the_builder_user_are_found_and_never_allowed(self):
        path = self.archive({'lib/a.pc': b'prefix=/private/var/folders/xy/build/out\n',
                             'lib/b': b'\x00owner=andrew;', 'lib/c': b'andrewsmith is not the builder'})
        allow = {'studio': [('*', frozenset({'/home/x/'}))]}
        findings = privacy.scan(path, 'studio', folders=['/var/folders/xy/build'], users=['andrew'], allow=allow)
        self.assertEqual([(item['path'], item['kind']) for item in findings],
                         [('lib/a.pc', 'build-folder'), ('lib/b', 'builder-user')])

    def test_the_allow_list_covers_only_its_component_path_and_exact_matches(self):
        path = self.archive({'app/node_modules/x/README.md': b'see /home/alice/project and /home/bob/x',
                             'bin/server': b'/home/alice/'})
        allow = {'clickstack': [('app/node_modules/*', frozenset({'/home/alice/'}))]}
        found = {(item['path'], item['match']) for item in privacy.scan(path, 'clickstack', allow=allow)}
        self.assertEqual(found, {('app/node_modules/x/README.md', '/home/bob/'), ('bin/server', '/home/alice/')})
        self.assertEqual(len(privacy.scan(path, 'studio', allow=allow)), 3)

    def test_a_damaged_nested_archive_is_read_as_plain_bytes(self):
        broken = bytearray(tar_bytes({'x': b'data'}))
        broken[100:108] = b'\xff' * 8  # corrupt the header checksum region
        path = self.archive({'testdata/broken.tar': bytes(broken) + b'/Users/fixture/'})
        self.assertEqual([item['match'] for item in privacy.scan(path, 'go', allow={})], ['/Users/fixture/'])

    def test_a_match_split_across_read_chunks_is_found(self):
        data = b'x' * (privacy.CHUNK - 5) + b'/Users/split/' + b'y' * 10
        path = self.archive({'bin/large': data})
        self.assertEqual([item['match'] for item in privacy.scan(path, 'studio', allow={})], ['/Users/split/'])

    def test_an_unpacked_directory_is_scanned_like_its_archive(self):
        payload = self.root / 'payload'
        (payload / 'bin').mkdir(parents=True)
        (payload / 'bin/agent').write_bytes(b'\x00/Users/builder/.cargo/x')
        self.assertEqual([item['path'] for item in privacy.scan(payload, 'agent', allow={})], ['bin/agent'])

    def test_the_checked_in_allow_list_is_explicit(self):
        allowed = privacy.load_allow()
        self.assertNotIn('studio', allowed)
        self.assertNotIn('agent', allowed)
        for bad in ({'schema_version': 1, 'entries': [{'component': 'go', 'path': '*', 'matches': ['*'], 'reason': 'x'}]},
                    {'schema_version': 1, 'entries': [{'component': 'go', 'path': '*', 'matches': ['/home/x/']}]}):
            file = self.root / 'allow.json'
            file.write_text(json.dumps(bad))
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                privacy.load_allow(file)

    def test_the_command_exits_1_and_names_each_finding(self):
        path = self.archive({'bin/agent': b'\x00/Users/builder/.cargo/x'})
        output = io.StringIO()
        with unittest.mock.patch('sys.stdout', output):
            self.assertEqual(privacy.main(['--component', 'agent', '--archive', str(path)]), 1)
        self.assertIn('agent: bin/agent names a home path: /Users/builder/', output.getvalue())


if __name__ == '__main__':
    import unittest.mock  # noqa: F401
    unittest.main()
