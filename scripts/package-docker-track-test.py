#!/usr/bin/env python3
"""Published Docker metadata validation; no Docker daemon or publication access."""
import copy
import hashlib
import importlib.util
import json
from pathlib import Path
import unittest
from unittest import mock

spec = importlib.util.spec_from_file_location('producer', Path(__file__).with_name('package-docker-track.py'))
producer = importlib.util.module_from_spec(spec)
spec.loader.exec_module(producer)
TARGET = 'docker-linux-arm64'


class ProducerTests(unittest.TestCase):
    def setUp(self):
        components = {
            name: {'version': '1.0.0', 'source_commit': 'a' * 40,
                   'artifacts': {TARGET: {'uri': f'https://github.com/gethamster/oss-system/releases/download/v1/{name}.tar.gz',
                                         'bytes': 1, 'sha256': 'a' * 64}}}
            for name in ('horde', 'bridge', 'studio')
        }
        self.policy = {'tracks': {'developer-preview': {'components': components,
                       'targets': {TARGET: {'components': list(components)}}}}}
        self.distribution = {'schemaVersion': 1, 'repository': 'gethamster/system',
                             'compositionProfile': 'host-docker',
                             'applications': {'studio': {'sourceCommit': 'a' * 40}}, 'images': {}}
        self.image('deliver', 'b')
        self.image('studio', 'c')
        self.value = {'schemaVersion': 2, 'distribution': self.distribution,
                      'components': {
                          name: {'version': item['version'], 'source_commit': item['source_commit'],
                                 'artifact': item['artifacts'][TARGET],
                                 'placements': [{'image': 'studio' if name == 'studio' else 'deliver',
                                                 'files': [{'archivePath': 'bin/' + name,
                                                            'imagePath': 'usr/local/bin/' + name,
                                                            'sha256': 'a' * 64, 'bytes': 1, 'mode': 0o755}]}]}
                          for name, item in components.items()}}

    def image(self, name, digest):
        self.distribution['images'][name] = {'image': 'ghcr.io/gethamster/' + name + '@sha256:' + digest * 64,
            'imageId': 'sha256:' + digest * 64, 'sourceCommit': 'f' * 40}


    def test_stale_application_sources_fail_without_changing_execution_profiles(self):
        selected = self.policy['tracks']['developer-preview']
        selected['targets'][TARGET]['components'].append('agent')
        selected['components']['agent'] = copy.deepcopy(selected['components']['horde'])
        self.value['components']['agent'] = copy.deepcopy(self.value['components']['horde'])
        self.value['components']['agent']['placements'][0]['files'][0]['imagePath'] = 'opt/agent'
        self.distribution['applications']['agent'] = {
            scope: {'sourceCommit': 'a' * 40, 'execution': {'profile': 'studio' if scope == 'standalone' else scope, 'modelProvider': 'chatgpt'}}
            for scope in ('local', 'standalone')}
        expected = copy.deepcopy(self.distribution['applications'])
        value = copy.deepcopy(self.value)
        producer.validate_metadata(value, selected, TARGET)
        self.assertEqual(value['distribution']['applications'], expected)
        value['distribution']['applications']['studio']['sourceCommit'] = 'b' * 40
        with self.assertRaisesRegex(ValueError, 'Studio application source'):
            producer.validate_metadata(value, selected, TARGET)
        value['distribution']['applications']['studio']['sourceCommit'] = 'a' * 40
        value['distribution']['applications']['agent']['standalone']['sourceCommit'] = 'b' * 40
        with self.assertRaisesRegex(ValueError, 'Agent application source'):
            producer.validate_metadata(value, selected, TARGET)


    def test_automation_verifies_v2_without_docker_effects(self):
        spec = importlib.util.spec_from_file_location('update', Path(__file__).with_name('update-release-tracks.py'))
        update = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(update)
        value = copy.deepcopy(self.value)
        selected = self.policy['tracks']['developer-preview']
        class Contracts:
            unique = staticmethod(producer.unique)
        def check(value):
            data = producer.encode(value)
            selected['targets'][TARGET]['manifest'] = {'bytes': len(data), 'sha256': hashlib.sha256(data).hexdigest()}
            update.verify_target(data, self.policy, TARGET, Contracts, None, None)
        with mock.patch('subprocess.check_output', side_effect=AssertionError('pure validation used Docker')):
            check(value)
            value['components']['bridge']['placements'][0]['files'][0]['imagePath'] = 'usr/local/bin/horde'
            with self.assertRaisesRegex(ValueError, 'overlapping'):
                check(value)


    def test_tree_paths_overlaps_mixed_variants_and_bounds_fail_before_effects(self):
        result = copy.deepcopy(self.value)
        result['components']['horde']['placements'] = [{'image': 'deliver', 'tree': {
            'archiveRoot': '.', 'imageRoot': 'opt/horde', 'sha256': 'a' * 64,
            'fileCount': 2, 'bytes': 2}}]
        selected = self.policy['tracks']['developer-preview']
        for field, value in [('fileCount', 0), ('fileCount', 300001), ('bytes', 8 * 1024**3 + 1), ('sha256', 'bad')]:
            changed = copy.deepcopy(result)
            changed['components']['horde']['placements'][0]['tree'][field] = value
            with self.assertRaises(ValueError):
                producer.validate_metadata(changed, selected, TARGET)
        result['components']['horde']['placements'][0]['files'] = []
        with self.assertRaises(ValueError):
            producer.validate_metadata(result, selected, TARGET)


    def test_packaging_only_image_is_bound_without_inventing_a_component(self):
        self.image('sandbox', 'f')
        value = copy.deepcopy(self.value)
        selected = self.policy['tracks']['developer-preview']
        producer.validate_metadata(value, selected, TARGET)
        self.assertEqual(set(value['components']), {'horde', 'bridge', 'studio'})
        invalid = copy.deepcopy(value)
        invalid['distribution']['images']['sandbox']['imageId'] = 'unverified'
        with self.assertRaisesRegex(ValueError, 'image content identity'):
            producer.validate_metadata(invalid, selected, TARGET)
        invalid = copy.deepcopy(value)
        del invalid['components']['horde']
        with self.assertRaisesRegex(ValueError, 'component set'):
            producer.validate_metadata(invalid, selected, TARGET)


class RetiredTargetTests(unittest.TestCase):
    def test_command_refuses_to_write_a_new_docker_target(self):
        with self.assertRaises(SystemExit) as raised:
            producer.main()
        self.assertIn('no longer a System release target', str(raised.exception))


if __name__ == '__main__':
    unittest.main()
