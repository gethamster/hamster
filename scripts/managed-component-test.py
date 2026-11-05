#!/usr/bin/env python3
import copy
import hashlib
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest

spec = importlib.util.spec_from_file_location('managed_component', Path(__file__).with_name('managed-component.py'))
managed = importlib.util.module_from_spec(spec)
spec.loader.exec_module(managed)


class ManagedComponentTests(unittest.TestCase):
    def test_import_reuses_measured_binary_and_rejects_changed_bytes_or_receipts(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            artifacts = root / 'artifacts'
            artifacts.mkdir()
            binary = b'\x7fELF\x02\x01' + b'\0' * 12 + b'\x3e\0retained executable'
            (artifacts / 'releases').write_bytes(binary)
            (artifacts / 'LICENSE').write_text('retained license')
            rows = [{'name': path.name, 'sha256': managed.producer.sha(path), 'size': path.stat().st_size}
                    for path in sorted(artifacts.iterdir())]
            plan = {'platform': managed.producer.PLATFORM,
                    'components': {'releases': {'sourceCommit': 'a' * 40, 'acquisition': 'source'}}}
            receipt = {'build': {'schema_version': 1, 'id': 'b' * 64, 'state': 'succeeded',
                       'source': {'commit_sha': 'a' * 40, 'tree_sha': 'c' * 40},
                       'configuration': {'platform': 'linux/amd64', 'required_checks': ['test']}},
                       'result': {'outcome': {'status': 'succeeded', 'artifacts': rows,
                                  'checks': [{'name': 'test', 'passed': True, 'evidence_sha256': 'd' * 64}]}}}
            path = root / 'receipt.json'
            def apply(value, output):
                path.write_text(json.dumps(value))
                return managed.import_component(plan, 'releases', path, managed.producer.sha(path),
                                                artifacts, 'releases', root / output)
            apply(receipt, 'one')
            apply(receipt, 'two')
            self.assertEqual((root / 'one/bin/releases').read_bytes(), binary)
            self.assertEqual(managed.producer.inventory(root / 'one'), managed.producer.inventory(root / 'two'))
            provenance = json.loads((root / 'one.provenance.json').read_text())
            self.assertEqual(provenance['inputs'][0]['buildId'], 'b' * 64)
            self.assertEqual(provenance['sourceCommit'], 'a' * 40)
            for field, value in [('state', 'running'), ('schema_version', 2)]:
                changed = copy.deepcopy(receipt)
                changed['build'][field] = value
                with self.assertRaises(ValueError):
                    apply(changed, 'invalid')
            changed = copy.deepcopy(receipt)
            changed['result']['outcome']['checks'][0]['passed'] = False
            with self.assertRaises(ValueError):
                apply(changed, 'failed-check')
            path.write_text(json.dumps(receipt))
            with self.assertRaisesRegex(ValueError, 'receipt SHA256'):
                managed.import_component(plan, 'releases', path, 'e' * 64, artifacts, 'releases', root / 'changed-receipt')
            (artifacts / 'releases').write_bytes(binary + b'changed')
            with self.assertRaisesRegex(ValueError, 'Retained artifact differs'):
                apply(receipt, 'changed-artifact')


if __name__ == '__main__':
    unittest.main()
