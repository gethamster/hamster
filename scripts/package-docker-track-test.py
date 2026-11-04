#!/usr/bin/env python3
"""Real archive/file fixtures; no Docker daemon or publication access."""
import copy
import hashlib
import importlib.util
import io
import json
from pathlib import Path
import subprocess
import tarfile
import tempfile
import unittest
from unittest import mock

spec = importlib.util.spec_from_file_location('producer', Path(__file__).with_name('package-docker-track.py'))
producer = importlib.util.module_from_spec(spec)
spec.loader.exec_module(producer)
TARGET = 'docker-linux-arm64'


class ProducerTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.policy = {'tracks': {'developer-preview': {'components': {}, 'targets': {TARGET: {'components': ['horde', 'bridge', 'studio']}}}}}
        self.distribution = {'schemaVersion': 1, 'repository': 'gethamster/system', 'compositionProfile': 'host-docker',
                             'version': 'existing-package', 'assets': {'keep-resources': {'bytes': 12}},
                             'applications': {'keep': 'all existing application configuration',
                                              'studio': {'sourceCommit': 'a' * 40}}, 'images': {}}
        self.placements = {}
        self.files = {}
        for component, image in [('horde', 'deliver'), ('bridge', 'deliver'), ('studio', 'studio')]:
            self.package(component, (component + '-old').encode(), '1.0.0', 'a' * 40)
            path = 'usr/local/bin/' + component
            self.files[image, path] = (component + '-old').encode()
            self.placements[component] = [{'image': image, 'paths': {'bin/' + component: path}}]
        self.image('deliver', 'b')
        self.image('studio', 'c')

    def image(self, name, digest):
        self.distribution['images'][name] = {'image': 'ghcr.io/gethamster/' + name + '@sha256:' + digest * 64,
            'imageId': 'sha256:' + digest * 64, 'sourceCommit': 'f' * 40}

    def package(self, name, content, version, source):
        path = self.root / (name + '-' + version + '.tar.gz')
        with tarfile.open(path, 'w:gz') as archive:
            header = tarfile.TarInfo('bin/' + name)
            header.size, header.mode = len(content), 0o755
            archive.addfile(header, io.BytesIO(content))
        pin = {'uri': 'https://github.com/gethamster/oss-system/releases/download/' + version + '/' + path.name,
               'bytes': path.stat().st_size, 'sha256': hashlib.sha256(path.read_bytes()).hexdigest()}
        self.policy['tracks']['developer-preview']['components'][name] = {'version': version, 'source_commit': source,
                                                                         'artifacts': {TARGET: pin}}

    def read(self, image, path):
        name = image['image'].split('/')[2].split('@')[0]
        content = self.files[name, path]
        return {'sha256': hashlib.sha256(content).hexdigest(), 'bytes': len(content), 'mode': 0o755}

    def generate(self, read=None):
        return producer.generate(self.policy, 'developer-preview', TARGET, self.distribution,
                                 self.placements, self.root, read or self.read)

    def test_legacy_scope_keys_migrate_without_changing_artifact_identities(self):
        self.distribution['applications']['agent'] = {'foundry': {'asset': 'agent-foundry.tar.gz', 'execution': {'profile': 'studio'}}}
        self.distribution['bootstrapSources'] = {'foundry': {'asset': 'foundry-source.tar.gz'}}
        self.distribution['images']['foundry/core/deliver'] = self.distribution['images'].pop('deliver')
        for component in ('horde', 'bridge'):
            self.placements[component][0]['image'] = 'foundry/core/deliver'
        original = copy.deepcopy((self.distribution, self.placements))
        result = self.generate()
        self.assertEqual((self.distribution, self.placements), original)
        normalized = result['distribution']
        self.assertEqual(normalized['applications']['agent']['standalone'], original[0]['applications']['agent']['foundry'])
        self.assertEqual(normalized['bootstrapSources']['standalone'], original[0]['bootstrapSources']['foundry'])
        self.assertEqual(normalized['images']['standalone/core/deliver'], original[0]['images']['foundry/core/deliver'])
        self.assertNotIn('foundry', normalized['applications']['agent'])
        self.assertEqual(result['components']['horde']['placements'][0]['image'], 'standalone/core/deliver')

    def test_ambiguous_old_and_new_scope_keys_are_rejected_before_inspection(self):
        self.distribution['bootstrapSources'] = {'foundry': {}, 'standalone': {}}
        with self.assertRaisesRegex(ValueError, 'ambiguous installation scope'):
            self.generate(lambda *_: self.fail('ambiguous scope reached image inspection'))

    def test_studio_installer_alias_matches_version_without_repacking(self):
        old = 'studio-old-aarch64-apple-darwin.tar.gz'
        desired = 'studio-existing-package-aarch64-apple-darwin.tar.gz'
        pin = {'sha256': 'a' * 64, 'bytes': 17}
        uri = 'https://github.com/gethamster/system/releases/download/old/' + old
        self.distribution['platform'] = 'aarch64-apple-darwin'
        self.distribution['applications']['studio']['asset'] = old
        self.distribution['assets'][old] = pin
        self.distribution['assetSources'] = {old: uri}
        original = copy.deepcopy(self.distribution)
        result = self.generate()['distribution']
        self.assertEqual(self.distribution, original)
        self.assertEqual(result['applications']['studio']['asset'], desired)
        self.assertEqual(result['assets'][desired], pin)
        self.assertEqual(result['assetSources'][desired], uri)
        self.assertNotIn(old, result['assets'])
        self.assertNotIn(old, result['assetSources'])
        self.distribution['assets'][desired] = {'sha256': 'b' * 64, 'bytes': 17}
        with self.assertRaisesRegex(ValueError, 'conflicting Studio installer alias'):
            self.generate(lambda *_: self.fail('conflict reached image inspection'))

    def test_mixed_aggregate_update_reuses_unchanged_component_content_and_images(self):
        before = copy.deepcopy(self.generate())
        self.package('horde', b'horde-new', '2.0.0', 'd' * 40)
        # A changed archive cannot be claimed by the old aggregate contents.
        with self.assertRaisesRegex(ValueError, 'in-image file differs'):
            self.generate()
        self.files['deliver', 'usr/local/bin/horde'] = b'horde-new'
        self.image('deliver', 'e')
        after = self.generate()
        self.assertEqual(before['components']['bridge'], after['components']['bridge'])
        self.assertEqual(before['components']['studio'], after['components']['studio'])
        changed = {key for key in self.distribution['images']
                   if before['distribution']['images'][key] != after['distribution']['images'][key]}
        self.assertEqual(changed, {'deliver'})
        self.assertEqual(after['distribution']['applications'], before['distribution']['applications'])
        self.assertNotEqual(after['components']['horde']['source_commit'], after['distribution']['images']['deliver']['sourceCommit'])
        self.files['deliver', 'usr/local/bin/bridge'] = b'unannounced-bridge-change'
        with self.assertRaisesRegex(ValueError, 'in-image file differs'):
            self.generate()

    def test_paths_claims_and_images_are_validated_before_readback(self):
        original = copy.deepcopy(self.placements)
        for bad in ['../etc/passwd', '/etc/passwd', 'bin//file', './bin/file']:
            self.placements = copy.deepcopy(original)
            self.placements['studio'][0]['paths'] = {'bin/studio': bad}
            with self.assertRaises(ValueError):
                self.generate(lambda *_: self.fail('invalid input reached image inspection'))
        self.placements = copy.deepcopy(original)
        self.placements['bridge'][0]['paths'] = {'bin/bridge': 'usr/local/bin/horde'}
        with self.assertRaisesRegex(ValueError, 'overlapping'):
            self.generate(lambda *_: self.fail('overlap reached image inspection'))
        self.placements = original
        self.distribution['images']['studio']['image'] = 'evil.invalid/image:latest'
        with self.assertRaises(ValueError):
            self.generate(lambda *_: self.fail('bad image reached inspection'))

    def test_archive_tampering_and_missing_files_are_rejected(self):
        pin = self.policy['tracks']['developer-preview']['components']['studio']['artifacts'][TARGET]
        (self.root / pin['uri'].rsplit('/', 1)[1]).write_bytes(b'bad')
        with self.assertRaisesRegex(ValueError, 'archive length'):
            self.generate()

    def test_stale_application_sources_fail_without_changing_execution_profiles(self):
        self.package('agent', b'agent-old', '1.0.0', 'a' * 40)
        selected = self.policy['tracks']['developer-preview']
        selected['targets'][TARGET]['components'].append('agent')
        self.placements['agent'] = [{'image': 'deliver', 'paths': {'bin/agent': 'opt/agent'}}]
        self.files['deliver', 'opt/agent'] = b'agent-old'
        self.distribution['applications']['agent'] = {
            scope: {'sourceCommit': 'a' * 40, 'execution': {'profile': 'studio' if scope == 'standalone' else scope, 'modelProvider': 'chatgpt'}}
            for scope in ('local', 'standalone')}
        expected = copy.deepcopy(self.distribution['applications'])
        value = self.generate()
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
        value = self.generate()
        selected = self.policy['tracks']['developer-preview']
        class Contracts:
            unique = staticmethod(producer.unique)
        def check(value):
            data = producer.encode(value)
            selected['targets'][TARGET]['manifest'] = {'bytes': len(data), 'sha256': hashlib.sha256(data).hexdigest()}
            update.verify_target(data, self.policy, TARGET, Contracts, None, None)
        with mock.patch.object(producer.subprocess, 'check_output', side_effect=AssertionError('pure validation used Docker')):
            check(value)
            value['components']['bridge']['placements'][0]['files'][0]['imagePath'] = 'usr/local/bin/horde'
            with self.assertRaisesRegex(ValueError, 'overlapping'):
                check(value)

    def test_all_image_identities_precede_stopped_container_creation(self):
        images = list(self.distribution['images'].values())
        calls = []
        def output(args, **kwargs):
            calls.append(args)
            if args[1:3] == ['image', 'inspect']:
                image = next(x for x in images if x['image'] == args[3])
                return json.dumps([{'Id': image['imageId'], 'Os': 'linux', 'Architecture': 'arm64', 'RepoDigests': [image['image']]}]).encode()
            return b'created'
        def run(args, **kwargs):
            if args[1] == 'cp':
                path = Path(args[-1])
                path.write_bytes(b'file')
                path.chmod(0o755)
            return subprocess.CompletedProcess(args, 0)
        with mock.patch.object(producer.subprocess, 'check_output', side_effect=output), mock.patch.object(producer.subprocess, 'run', side_effect=run) as commands:
            with producer.DockerFiles(images) as reader:
                reader(images[0], 'usr/local/bin/horde')
        self.assertEqual([call[1:3] for call in calls[:2]], [['image', 'inspect'], ['image', 'inspect']])
        self.assertEqual(calls[2][1], 'create')
        self.assertEqual(commands.call_args.args[0][1:3], ['rm', '-v'])

    def test_wrong_platform_is_rejected_without_creating_a_container(self):
        images = list(self.distribution['images'].values())
        metadata = [{'Id': images[0]['imageId'], 'Os': 'linux', 'Architecture': 'amd64',
                     'RepoDigests': [images[0]['image']]}]
        with mock.patch.object(producer.subprocess, 'check_output', return_value=json.dumps(metadata).encode()) as calls:
            with self.assertRaisesRegex(ValueError, 'loaded image identity'):
                with producer.DockerFiles(images) as reader:
                    reader(images[0], 'usr/local/bin/horde')
        self.assertTrue(all(call.args[0][1:3] == ['image', 'inspect'] for call in calls.call_args_list))

    def tree_fixture(self):
        entries = {'a': {'kind': 'file', 'sha256': hashlib.sha256(b'a').hexdigest(), 'bytes': 1, 'mode': 0o755},
                   'nested/b': {'kind': 'file', 'sha256': hashlib.sha256(b'b').hexdigest(), 'bytes': 1, 'mode': 0o644},
                   'empty': {'kind': 'directory', 'mode': 0o755}}
        path = self.root / 'horde-tree.tar.gz'
        with tarfile.open(path, 'w:gz') as archive:
            for name, record in entries.items():
                header = tarfile.TarInfo(name)
                header.mode = record['mode']
                if record['kind'] == 'directory':
                    header.type = tarfile.DIRTYPE
                    archive.addfile(header)
                else:
                    content = name[-1].encode()
                    header.size = len(content)
                    archive.addfile(header, io.BytesIO(content))
        selected = self.policy['tracks']['developer-preview']
        selected['components']['horde']['artifacts'][TARGET] = {
            'uri': 'https://github.com/gethamster/oss-system/releases/download/v1/' + path.name,
            'sha256': hashlib.sha256(path.read_bytes()).hexdigest(), 'bytes': path.stat().st_size}
        self.placements['horde'] = [{'image': 'deliver', 'tree': {'archiveRoot': '.', 'imageRoot': 'opt/horde'}}]
        return entries

    def test_tree_binding_is_compact_deterministic_and_checks_all_entries(self):
        entries = self.tree_fixture()
        expected = producer.tree_identity(entries)
        self.assertEqual(expected, producer.tree_identity(dict(reversed(list(entries.items())))))
        def generate(actual):
            return producer.generate(self.policy, 'developer-preview', TARGET, self.distribution,
                                     self.placements, self.root, self.read, lambda *_: actual)
        result = generate(expected)
        self.assertEqual(result['components']['horde']['placements'][0]['tree'],
                         dict(expected, archiveRoot='.', imageRoot='opt/horde'))
        for field, value in [('sha256', 'e' * 64), ('fileCount', 3), ('bytes', 3)]:
            with self.subTest(field=field), self.assertRaisesRegex(ValueError, 'in-image tree differs'):
                generate(dict(expected, **{field: value}))
        for operation in ('changed', 'missing', 'extra', 'missing-directory'):
            changed = copy.deepcopy(entries)
            if operation == 'changed':
                changed['a']['sha256'] = 'f' * 64
            elif operation == 'missing':
                del changed['a']
            elif operation == 'missing-directory':
                del changed['empty']
            else:
                changed['extra'] = entries['a']
            with self.subTest(operation=operation), self.assertRaisesRegex(ValueError, 'in-image tree differs'):
                generate(producer.tree_identity(changed))

    def test_tree_paths_overlaps_mixed_variants_and_bounds_fail_before_effects(self):
        self.tree_fixture()
        for field in ('archiveRoot', 'imageRoot'):
            prior = self.placements['horde'][0]['tree'][field]
            self.placements['horde'][0]['tree'][field] = '../escape'
            with self.assertRaises(ValueError):
                self.generate(lambda *_: self.fail('invalid tree inspected'))
            self.placements['horde'][0]['tree'][field] = prior
        self.placements['bridge'][0]['paths']['bin/bridge'] = 'opt/horde/nested'
        with self.assertRaisesRegex(ValueError, 'overlapping'):
            self.generate(lambda *_: self.fail('overlap inspected'))
        with self.assertRaises(ValueError):
            producer.tree_identity({'../escape': {'kind': 'directory', 'mode': 0o755}})
        self.placements['bridge'][0]['paths']['bin/bridge'] = 'usr/local/bin/bridge'
        result = producer.generate(self.policy, 'developer-preview', TARGET, self.distribution,
                                  self.placements, self.root, self.read,
                                  lambda *_: producer.tree_identity(self.tree_fixture()))
        selected = self.policy['tracks']['developer-preview']
        for field, value in [('fileCount', 0), ('fileCount', 300001), ('bytes', 8 * 1024**3 + 1), ('sha256', 'bad')]:
            changed = copy.deepcopy(result)
            changed['components']['horde']['placements'][0]['tree'][field] = value
            with self.assertRaises(ValueError):
                producer.validate_metadata(changed, selected, TARGET)
        result['components']['horde']['placements'][0]['files'] = []
        with self.assertRaises(ValueError):
            producer.validate_metadata(result, selected, TARGET)

    def test_tree_reader_streams_every_entry_and_rejects_links(self):
        image = self.distribution['images']['deliver']
        buffer = io.BytesIO()
        entries = {'nested/file': {'kind': 'file', 'mode': 0o644,
                   'sha256': hashlib.sha256(b'content').hexdigest(), 'bytes': 7}}
        with tarfile.open(fileobj=buffer, mode='w') as archive:
            header = tarfile.TarInfo('./nested/file')
            header.mode, header.size = 0o644, 7
            archive.addfile(header, io.BytesIO(b'content'))
        process = mock.Mock(stdout=io.BytesIO(buffer.getvalue()))
        process.wait.return_value, process.poll.return_value = 0, 0
        reader = producer.DockerFiles([image])
        reader.verified = True
        reader.containers[image['image']] = 'owned-stopped-container'
        with mock.patch.object(producer.subprocess, 'Popen', return_value=process) as command:
            self.assertEqual(reader.tree(image, 'app'), producer.tree_identity(entries))
        self.assertEqual(command.call_args.args[0], ['docker', 'cp', 'owned-stopped-container:/app/.', '-'])
        buffer = io.BytesIO()
        with tarfile.open(fileobj=buffer, mode='w') as archive:
            header = tarfile.TarInfo('escape')
            header.type, header.linkname = tarfile.SYMTYPE, '/etc'
            archive.addfile(header)
        process.stdout = io.BytesIO(buffer.getvalue())
        with mock.patch.object(producer.subprocess, 'Popen', return_value=process):
            with self.assertRaisesRegex(ValueError, 'link or special'):
                reader.tree(image, 'app')

    def test_component_can_bind_complete_tree_and_disjoint_live_file(self):
        entries = self.tree_fixture()
        self.placements['horde'].append({'image': 'deliver', 'paths': {'a': 'usr/local/bin/horde'}})
        self.files['deliver', 'usr/local/bin/horde'] = b'a'
        def generate():
            return producer.generate(self.policy, 'developer-preview', TARGET, self.distribution,
                                     self.placements, self.root, self.read,
                                     lambda *_: producer.tree_identity(entries))
        result = generate()
        self.assertEqual(len(result['components']['horde']['placements']), 2)
        self.assertEqual(result['components']['horde']['placements'][1]['files'][0]['sha256'], entries['a']['sha256'])
        producer.validate_metadata(result, self.policy['tracks']['developer-preview'], TARGET)
        self.placements['horde'][1]['paths'] = {'a': 'opt/horde/a'}
        with self.assertRaisesRegex(ValueError, 'overlapping'):
            generate()

    def test_packaging_only_image_is_bound_without_inventing_a_component(self):
        self.image('sandbox', 'f')
        value = self.generate()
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
