#!/usr/bin/env python3
import copy
import hashlib
import importlib.util
import io
import json
from pathlib import Path
import tarfile
import tempfile
import unittest

spec = importlib.util.spec_from_file_location('snapshot', Path(__file__).with_name('verify-managed-snapshot.py'))
snapshot = importlib.util.module_from_spec(spec)
spec.loader.exec_module(snapshot)


def archive(path, config):
    files = {}
    def blob(value):
        data = json.dumps(value).encode()
        digest = hashlib.sha256(data).hexdigest()
        files['blobs/sha256/' + digest] = data
        return {'digest': 'sha256:' + digest}
    manifest = {'config': blob(config), 'layers': [{'digest': value} for value in config['rootfs']['diff_ids']]}
    files['index.json'] = json.dumps({'manifests': [blob(manifest)]}).encode()
    with tarfile.open(path, 'w') as output:
        for name, data in files.items():
            entry = tarfile.TarInfo(name); entry.size = len(data)
            output.addfile(entry, io.BytesIO(data))


class SnapshotTests(unittest.TestCase):
    def test_layers_extend_without_changing_runtime(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            base = {'os': 'linux', 'architecture': 'amd64', 'config': {'WorkingDir': '/sandbox', 'Cmd': ['sleep', 'infinity'], 'Env': ['PATH=/usr/bin']}, 'rootfs': {'diff_ids': ['sha256:' + 'a'*64]}}
            changed = copy.deepcopy(base); changed['rootfs']['diff_ids'].append('sha256:' + 'b'*64)
            archive(root/'base.tar', base); archive(root/'snapshot.tar', changed)
            self.assertTrue(snapshot.verify(root/'base.tar', root/'snapshot.tar')['runtime_unchanged'])
            changed['config']['WorkingDir'] = '/different'; archive(root/'snapshot.tar', changed)
            with self.assertRaisesRegex(ValueError, 'runtime'):
                snapshot.verify(root/'base.tar', root/'snapshot.tar')
            changed = copy.deepcopy(base); changed['rootfs']['diff_ids'] = ['sha256:' + 'c'*64, 'sha256:' + 'b'*64]
            archive(root/'snapshot.tar', changed)
            with self.assertRaisesRegex(ValueError, 'extend'):
                snapshot.verify(root/'base.tar', root/'snapshot.tar')


if __name__ == '__main__':
    unittest.main()
