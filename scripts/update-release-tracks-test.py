#!/usr/bin/env python3
"""Exercise authenticated publication proposal semantics without external writes."""
import copy
import base64
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import sys
import subprocess
import tempfile
import types
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
# Isolated operator locations: tests must not borrow the runner's deployment.
os.environ.update({
    'SYSTEM_PROJECT_ID': 'test-platform',
    'SYSTEM_ARTIFACT_BUCKET': 'test-system-artifacts',
    'SYSTEM_STATE_BUCKET': 'test-tenant-state',
    'SYSTEM_KMS_KEY': 'projects/test-platform/locations/us-central1/keyRings/test/cryptoKeys/releases/cryptoKeyVersions/1',
    'SYSTEM_VERTEX_SERVICE_ACCOUNT': 'test-vertex@test-platform.iam.gserviceaccount.com',
    'SYSTEM_PROVISIONER_SERVICE_ACCOUNT': 'test-provisioner@test-platform.iam.gserviceaccount.com',
    'SYSTEM_PUBLIC_ORIGIN': 'https://instance.example.com',
    'SYSTEM_INSTANCE_ID': 'test-instance',
    'SYSTEM_RUNTIME_USER': 'system-runtime',
    'SYSTEM_KATA_RESOURCE_PROFILE': 'standalone-build',
})


def manifest_fixture():
    # Model a future canonical enrollment in memory; never relabel the source.
    source = track_catalog.load(ROOT / 'distribution/tracks.example.json')
    configured = os.environ['SYSTEM_INSTANCE_ID'] + '-linux-x86_64'
    for entry in source['tracks'].values():
        if configured in entry['targets']:
            entry['targets']['standalone-linux-x86_64'] = entry['targets'].pop(configured)
        for component in entry['components'].values():
            if configured in component['artifacts']:
                component['artifacts']['standalone-linux-x86_64'] = component['artifacts'].pop(configured)
    return tracks.parse(json.dumps(source).encode())


sys.path.insert(0, sys.argv.pop(1))
from track_rollout import tracks
import track_catalog
import native_release

spec = importlib.util.spec_from_file_location('proposal', ROOT / 'scripts/update-release-tracks.py')
proposal = importlib.util.module_from_spec(spec)
spec.loader.exec_module(proposal)


class PublicationTests(unittest.TestCase):
    def setUp(self):
        self.manifest = manifest_fixture()
        preview = self.manifest['tracks']['developer-preview']
        self.component = copy.deepcopy(preview['components']['studio'])
        self.component['version'] = '0.2.0'
        self.component['source_commit'] = 'a' * 40
        for artifact in self.component['artifacts'].values():
            artifact['sha256'] = 'b' * 64
            if artifact['uri'].startswith('oci://'):
                artifact['uri'] = artifact['uri'].rsplit('@sha256:', 1)[0] + '@sha256:' + artifact['sha256']
        self.event = {'schema_version': 1, 'component': 'studio',
                      'expected_component_sha256': tracks.digest(preview['components']['studio']),
                      'release': self.component,
                      'targets': {key: copy.deepcopy(preview['targets'][key]) for key in self.component['artifacts']}}
        for target in self.event['targets'].values():
            target['manifest']['sha256'] = 'c' * 64

    def test_linux_point_keeps_other_components_runtimes_and_tracks(self):
        target = 'kubernetes-linux-x86_64'
        preview = self.manifest['tracks']['developer-preview']
        prior = preview['components']['studio']
        event = {
            'schema_version': 2, 'component': 'studio', 'target': target,
            'expected_point_sha256': tracks.digest({
                'revision': {key: prior[key] for key in ('version', 'source_commit')},
                'artifact': prior['artifacts'][target],
            }),
            'expected_manifest_sha256': preview['targets'][target]['manifest']['sha256'],
            'revision': {key: self.component[key] for key in ('version', 'source_commit')},
            'artifact': self.component['artifacts'][target],
            'descriptor': self.event['targets'][target],
        }
        updated = proposal.propose(self.manifest, event, tracks)
        expected = copy.deepcopy(self.manifest)
        entry = expected['tracks']['developer-preview']
        entry['components']['studio']['artifacts'][target] = event['artifact']
        entry['components']['studio']['target_revisions'] = {target: event['revision']}
        entry['targets'][target] = event['descriptor']
        for key in ('generation', 'release_id'):
            entry[key] = updated['tracks']['developer-preview'][key]
        self.assertEqual(updated, expected)
        self.assertEqual(proposal.propose(updated, event, tracks), updated)
        with self.assertRaisesRegex(ValueError, 'descriptor changed'):
            proposal.propose(self.manifest, dict(event, expected_manifest_sha256='0' * 64), tracks)

    def test_private_target_metadata_is_mirrored_only_after_verification(self):
        target = 'kubernetes-linux-x86_64'
        selected = self.manifest['tracks']['developer-preview']
        value = {'components': {name: {
            'image': selected['components'][name]['artifacts'][target]['uri'].removeprefix('oci://'),
            'version': selected['components'][name]['version'],
            'source_commit': selected['components'][name]['source_commit'],
        } for name in selected['targets'][target]['components']}}
        data = json.dumps(value).encode()
        pin = selected['targets'][target]['manifest']
        pin.update(uri='https://github.com/gethamster/oss-system/releases/download/v1/target.json',
                   bytes=len(data), sha256=hashlib.sha256(data).hexdigest())
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / 'download.json'
            source.write_bytes(data)
            storage = mock.Mock()
            def verify(destination, **kwargs):
                proposal.verify_targets(self.manifest, {'targets': {target: {}}}, tracks,
                    native_release, None, Path(directory) / destination, **kwargs)
            for name in ('read-only', 'publish', 'corrupt'):
                (Path(directory) / name).mkdir()
            with mock.patch.object(proposal, 'fetch_event', return_value=source):
                verify('read-only')
                storage.immutable.assert_not_called()
                verify('publish', metadata_store=storage)
                storage.immutable.assert_called_once_with(source,
                    'gs://test-system-artifacts/releases/metadata/' + pin['sha256'] + '.json')
                storage.reset_mock()
                source.write_bytes(data + b'corrupt')
                with self.assertRaisesRegex(ValueError, 'immutable pin'):
                    verify('corrupt', metadata_store=storage)
                storage.immutable.assert_not_called()

    def test_changes_one_component_and_only_preview(self):
        updated = proposal.propose(self.manifest, self.event, tracks)
        self.assertEqual(updated['tracks']['general-release'], self.manifest['tracks']['general-release'])
        self.assertEqual(updated['tracks']['early-release'], self.manifest['tracks']['early-release'])
        self.assertEqual(updated['tracks']['developer-preview']['components']['agent'], self.manifest['tracks']['developer-preview']['components']['agent'])
        self.assertEqual(updated['tracks']['developer-preview']['components']['studio'], self.component)
        self.assertEqual(updated['tracks']['developer-preview']['generation'],
                         max(entry['generation'] for entry in self.manifest['tracks'].values()) + 1)

    def test_configured_target_cannot_receive_new_component_publication(self):
        target = os.environ['SYSTEM_INSTANCE_ID'] + '-linux-x86_64'
        current = self.manifest['tracks']['developer-preview']
        current['targets'][target] = current['targets'].pop('standalone-linux-x86_64')
        self.event['targets'][target] = self.event['targets'].pop('standalone-linux-x86_64')
        for component in current['components'].values():
            if 'standalone-linux-x86_64' in component['artifacts']:
                component['artifacts'][target] = component['artifacts'].pop('standalone-linux-x86_64')
        self.event['release']['artifacts'][target] = self.event['release']['artifacts'].pop('standalone-linux-x86_64')
        self.event['expected_component_sha256'] = tracks.digest(current['components']['studio'])
        with self.assertRaisesRegex(ValueError, 'read-only'):
            proposal.propose(self.manifest, self.event, tracks)

    def test_rejects_stale_replay_and_conflicting_version(self):
        updated = proposal.propose(self.manifest, self.event, tracks)
        self.assertEqual(proposal.propose(updated, self.event, tracks), updated)
        self.event['release'] = copy.deepcopy(self.component)
        self.event['release']['version'] = '0.3.0'
        with self.assertRaisesRegex(ValueError, 'stale'):
            proposal.propose(updated, self.event, tracks)
        self.event['release']['version'] = self.manifest['tracks']['developer-preview']['components']['studio']['version']
        with self.assertRaisesRegex(ValueError, 'immutable'):
            proposal.propose(self.manifest, self.event, tracks)

    def test_noop_does_not_increment_or_mutate_input(self):
        before = copy.deepcopy(self.manifest)
        self.event['release'] = copy.deepcopy(before['tracks']['developer-preview']['components']['studio'])
        self.assertEqual(proposal.propose(self.manifest, self.event, tracks), before)
        self.assertEqual(self.manifest, before)

    def test_rejects_extra_fields_or_target_membership_changes(self):
        self.event['checks_passed'] = True
        with self.assertRaises(ValueError):
            proposal.propose(self.manifest, self.event, tracks)
        del self.event['checks_passed']
        next(iter(self.event['targets'].values()))['components'].remove('agent')
        with self.assertRaises(ValueError):
            proposal.propose(self.manifest, self.event, tracks)

    def test_target_metadata_must_match_every_selected_component(self):
        selected = self.manifest['tracks']['developer-preview']
        original_target = next(iter(selected['targets']))
        # This case exercises legacy native metadata independently of which
        # deployment target the committed bootstrap currently selects.
        target = 'local-linux-x86_64'
        descriptor = selected['targets'][original_target]
        selected['targets'] = {target: descriptor}
        selected['components'] = {name: selected['components'][name] for name in descriptor['components']}
        for component in selected['components'].values():
            component['artifacts'] = {target: component['artifacts'][original_target]}
        native = {'artifacts': {
            name: dict(component['artifacts'][target], version=component['version'], source_commit=component['source_commit'])
            for name, component in selected['components'].items() if target in component['artifacts']
        }}
        raw = json.dumps(native).encode()
        import hashlib
        selected['targets'][target]['manifest'].update(sha256=hashlib.sha256(raw).hexdigest(), bytes=len(raw))
        proposal.verify_target(raw, self.manifest, target, tracks, None, None)
        native['artifacts']['studio']['source_commit'] = 'f' * 40
        raw = json.dumps(native).encode()
        selected['targets'][target]['manifest'].update(sha256=hashlib.sha256(raw).hexdigest(), bytes=len(raw))
        with self.assertRaises(ValueError):
            proposal.verify_target(raw, self.manifest, target, tracks, None, None)

    def test_container_target_still_matches_oci_images(self):
        target = 'docker-linux-x86_64'
        component = {'version': '0.2.0', 'source_commit': 'a' * 40,
                     'artifacts': {target: {'uri': 'oci://ghcr.io/gethamster/studio@sha256:' + 'b' * 64,
                                           'sha256': 'b' * 64, 'bytes': 100}}}
        selected = {'components': {'studio': component},
                    'targets': {target: {'components': ['studio'], 'manifest': {}}}}
        manifest = {'tracks': {'developer-preview': selected}}
        value = {'components': {'studio': {'image': component['artifacts'][target]['uri'][6:],
                                           'version': component['version'], 'source_commit': component['source_commit']}}}
        for valid in (True, False):
            if not valid:
                value['components']['studio']['image'] = 'wrong-image'
            raw = json.dumps(value).encode()
            selected['targets'][target]['manifest'].update(bytes=len(raw), sha256=hashlib.sha256(raw).hexdigest())
            if valid:
                proposal.verify_target(raw, manifest, target, tracks, None, None)
            else:
                with self.assertRaisesRegex(ValueError, 'selected component'):
                    proposal.verify_target(raw, manifest, target, tracks, None, None)


class StudioTargetTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.temporary = tempfile.TemporaryDirectory()
        cls.addClassCleanup(cls.temporary.cleanup)
        cls.directory = Path(cls.temporary.name)
        for name in ('standalone', 'system'):
            subprocess.run(['openssl', 'ecparam', '-name', 'prime256v1', '-genkey',
                            '-noout', '-out', str(cls.directory / name)], check=True, capture_output=True)
            subprocess.run(['openssl', 'pkey', '-in', str(cls.directory / name), '-pubout',
                            '-out', str(cls.directory / (name + '.pub'))], check=True, capture_output=True)
        spec = importlib.util.spec_from_file_location('test_studio_runtime',
            Path(native_release.__file__).resolve().parents[1] / 'standalone/runtime.py')
        cls.runtime = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(cls.runtime)

    def setUp(self):
        runtime = self.runtime
        def artifact(name, suffix='tar.gz'):
            return {'uri': f'gs://test-system-artifacts/releases/standalone-current/{name}.{suffix}',
                    'sha256': 'a' * 64, 'bytes': 100}
        components = {name: dict(artifact(name), source_commit='1' * 40, entrypoints=entries)
                      for name, entries in runtime.ENTRYPOINTS.items()}
        components['openshell'].update(version=runtime.OPENSHELL_VERSION, source_commit=runtime.OPENSHELL_REVISION)
        components['zitadel']['source_commit'] = runtime.IDENTITY_REVISION
        self.native = {
            'schema_version': 3, 'kind': 'standalone-native-openshell-vertex',
            'platform': {'os': 'linux', 'architecture': 'x86_64'},
            'source': {'repository': 'gethamster/system', 'commit': '1' * 40, 'tree': '2' * 40,
                       'archive': artifact('system-source'), 'bundle': artifact('system-source', 'bundle')},
            'components': components,
            'agent': {'profile': 'studio', 'sandbox_backend': 'openshell', 'model_provider': 'vertex',
                      'model_id': 'gemini-4-hydrogen', 'deployment_id': 'build:' + '3' * 32,
                      'source_revision': 'source:' + '4' * 64, 'package_manifest_sha256': 'b' * 64},
            'model': {'auth': 'attached-service-account', 'binding': {'project_id': 'test-platform',
                      'location': 'global', 'model_id': 'gemini-4-hydrogen', 'service_account': runtime.SERVICE_ACCOUNT},
                      'policy': {'max_calls': 32, 'max_input_bytes': 1048576, 'max_output_bytes': 1048576,
                                 'max_output_tokens': 32768, 'duration_seconds': 1800,
                                 'aggregate': {'max_calls': 512, 'max_input_bytes': 16777216,
                                               'max_output_bytes': 16777216, 'window_seconds': 3600}}},
            'sandbox': {'guest_image': 'us-central1-docker.pkg.dev/test-platform/sandboxes/guest@sha256:' + 'c' * 64,
                        'vm_policy': artifact('vm-policy', 'json'), 'resource_profile': 'standalone-build', 'concurrency': 4},
        }
        self.target = 'standalone-linux-x86_64'
        selected = {'generation': 1, 'release_id': 'studio-test', 'feature_flags': {},
                    'components': {name: {'version': pin.get('version', pin['source_commit']),
                                         'source_commit': pin['source_commit'],
                                         'artifacts': {self.target: {key: pin[key] for key in ('uri', 'sha256', 'bytes')}}}
                                   for name, pin in components.items()},
                    'targets': {self.target: {'components': list(components), 'manifest': artifact('manifest', 'json')}}}
        self.manifest = {'schema_version': 1, 'tracks': {name: copy.deepcopy(selected) for name in tracks.TRACKS}}

    def signed(self, value=None, key='standalone'):
        payload = json.dumps(self.native if value is None else value).encode()
        path = self.directory / 'payload'
        path.write_bytes(payload)
        signature = subprocess.check_output(['openssl', 'dgst', '-sha256', '-sign', str(self.directory / key), str(path)])
        return json.dumps({'schema_version': 1, 'key_id': 'system-releases-v1',
                           'payload': base64.b64encode(payload).decode(),
                           'signature': base64.b64encode(signature).decode()}).encode()

    def verify(self, raw):
        pin = self.manifest['tracks']['developer-preview']['targets'][self.target]['manifest']
        pin.update(bytes=len(raw), sha256=hashlib.sha256(raw).hexdigest())
        with mock.patch.object(proposal, 'STANDALONE_PUBLIC_KEY', self.directory / 'standalone.pub'):
            proposal.verify_target(raw, self.manifest, self.target, tracks, native_release, self.directory / 'system.pub')

    def test_pinned_studio_public_key_matches_existing_authority(self):
        der = subprocess.check_output(['openssl', 'pkey', '-pubin', '-in', str(proposal.STANDALONE_PUBLIC_KEY), '-outform', 'DER'])
        self.assertEqual(hashlib.sha256(der).hexdigest(), '6f3cd321c96c8b116ec6ccb794b18e6e0e5a10b72d128f8e4328fa4c6b7a2c69')

    def test_retained_native_components_use_studio_key_without_new_extensions(self):
        self.assertNotIn('delivery_threads', self.native)
        self.assertEqual(len(self.native['components']), 8)
        self.verify(self.signed())

    def test_target_key_must_match_signed_deployment_kind(self):
        self.verify(self.signed())
        target = os.environ['SYSTEM_INSTANCE_ID'] + '-linux-x86_64'
        for selected in self.manifest['tracks'].values():
            selected['targets'][target] = selected['targets'].pop(self.target)
            for component in selected['components'].values():
                component['artifacts'][target] = component['artifacts'].pop(self.target)
        self.target = target
        with self.assertRaisesRegex(ValueError, 'deployment kind'):
            self.verify(self.signed())

    def test_other_native_targets_retain_the_system_signing_key(self):
        target = 'local-linux-x86_64'
        for selected in self.manifest['tracks'].values():
            selected['targets'][target] = selected['targets'].pop(self.target)
            for component in selected['components'].values():
                component['artifacts'][target] = component['artifacts'].pop(self.target)
        raw = self.signed({'artifacts': self.native['components']}, key='system')
        self.manifest['tracks']['developer-preview']['targets'][target]['manifest'].update(
            bytes=len(raw), sha256=hashlib.sha256(raw).hexdigest())
        with mock.patch.object(proposal, 'STANDALONE_PUBLIC_KEY', self.directory / 'standalone.pub'):
            proposal.verify_target(raw, self.manifest, target, tracks, native_release, self.directory / 'system.pub')
            with self.assertRaises(RuntimeError):
                proposal.verify_target(raw, self.manifest, target, tracks, native_release, self.directory / 'standalone.pub')

    def test_wrong_authority_and_tampered_payload_are_rejected(self):
        with self.assertRaises(RuntimeError):
            self.verify(self.signed(key='system'))
        envelope = json.loads(self.signed())
        tampered = copy.deepcopy(self.native)
        tampered['components']['studio']['bytes'] += 1
        envelope['payload'] = base64.b64encode(json.dumps(tampered).encode()).decode()
        with self.assertRaises(RuntimeError):
            self.verify(json.dumps(envelope).encode())

    def test_signed_native_pins_must_match_every_selected_field(self):
        raw = self.signed()
        selected = self.manifest['tracks']['developer-preview']
        original = copy.deepcopy(selected)
        for field, changed in [('source_commit', 'f' * 40), ('version', 'different'),
                               ('uri', 'gs://test-system-artifacts/releases/other.tar.gz'),
                               ('sha256', 'f' * 64), ('bytes', 101)]:
            with self.subTest(field=field):
                self.manifest['tracks']['developer-preview'] = copy.deepcopy(original)
                component = self.manifest['tracks']['developer-preview']['components']['studio']
                if field in ('version', 'source_commit'):
                    component[field] = changed
                else:
                    component['artifacts'][self.target][field] = changed
                with self.assertRaisesRegex(ValueError, 'provenance'):
                    self.verify(raw)
        self.manifest['tracks']['developer-preview'] = copy.deepcopy(original)
        self.native['components'].pop('zitadel')
        with self.assertRaisesRegex(ValueError, 'components'):
            self.verify(self.signed())

    def test_legacy_schema_and_unsigned_studio_metadata_are_rejected(self):
        self.native['schema_version'] = 2
        self.native['components'].pop('zitadel')
        with self.assertRaisesRegex(ValueError, 'schema 3'):
            self.verify(self.signed())
        with self.assertRaises((ValueError, KeyError)):
            self.verify(json.dumps(self.native).encode())


class EventFetchTests(unittest.TestCase):
    def test_public_event_fetch_is_bounded_and_hash_pinned(self):
        import hashlib
        import io
        data = b'{"signed":"event"}'
        digest = hashlib.sha256(data).hexdigest()
        uri = 'https://dl.tryhamster.dev/releases/component-events/' + digest + '.json'
        with tempfile.TemporaryDirectory() as temporary:
            opener = mock.Mock()
            opener.open.return_value = io.BytesIO(data)
            with mock.patch.object(proposal.urllib.request, 'build_opener', return_value=opener):
                self.assertEqual(proposal.fetch_event(uri, Path(temporary)).read_bytes(), data)
            opener.open.return_value = io.BytesIO(b'tampered')
            with mock.patch.object(proposal.urllib.request, 'build_opener', return_value=opener):
                with self.assertRaisesRegex(ValueError, 'immutable object identity'):
                    proposal.fetch_event(uri, Path(temporary))
        for invalid in (uri.replace('dl.tryhamster.dev', 'dl.tryhamster.dev.evil'),
                        uri + '?credential=x', uri.replace('/component-events/', '/other/')):
            with self.assertRaises(ValueError):
                proposal.fetch_event(invalid, Path('/unused'))

    def test_private_event_fetch_binds_exact_object_generation_and_hash(self):
        import hashlib
        data = b'{"signed":"event"}'
        digest = hashlib.sha256(data).hexdigest()
        uri = f'gs://test-system-artifacts/releases/component-events/{digest}.json'
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            def copy(args, **kwargs):
                self.assertEqual(args[3], uri + '#7')
                self.assertEqual(args[-2:], ['--project', 'test-platform'])
                Path(args[4]).write_bytes(data)
            with mock.patch.object(proposal.subprocess, 'check_output', return_value=b'{"size":18,"generation":"7"}'), mock.patch.object(proposal.subprocess, 'run', side_effect=copy):
                self.assertEqual(proposal.fetch_event(uri, directory).read_bytes(), data)
            with mock.patch.object(proposal.subprocess, 'check_output', return_value=b'{"size":19,"generation":"7"}'), mock.patch.object(proposal.subprocess, 'run', side_effect=copy):
                with self.assertRaisesRegex(ValueError, 'immutable object identity'):
                    proposal.fetch_event(uri, directory)
            def corrupt(args, **kwargs):
                Path(args[4]).write_bytes(b'{"signed":"wrong"}')
            with mock.patch.object(proposal.subprocess, 'check_output', return_value=b'{"size":18,"generation":"7"}'), mock.patch.object(proposal.subprocess, 'run', side_effect=corrupt):
                with self.assertRaisesRegex(ValueError, 'immutable object identity'):
                    proposal.fetch_event(uri, directory)

    def test_private_event_fetch_rejects_foreign_or_mutable_sources_before_access(self):
        for uri in ['gs://foreign/releases/component-events/' + 'a' * 64 + '.json',
                    'gs://test-system-artifacts/channels/event.json',
                    'gs://test-system-artifacts/releases/component-events/' + 'a' * 64 + '.json#7']:
            with self.subTest(uri=uri), mock.patch.object(proposal.subprocess, 'check_output') as access:
                with self.assertRaises(ValueError):
                    proposal.fetch_event(uri, Path('/tmp'))
                access.assert_not_called()



if __name__ == '__main__':
    unittest.main()
