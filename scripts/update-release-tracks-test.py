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
    source = track_catalog.load(ROOT / 'distribution/tracks.json')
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
automation_spec = importlib.util.spec_from_file_location('automation', ROOT / 'scripts/release-track-automation.py')
automation = importlib.util.module_from_spec(automation_spec)
automation_spec.loader.exec_module(automation)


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


class AutomationTests(unittest.TestCase):
    def test_source_placeholders_resolve_without_rewriting_artifact_identity(self):
        source = manifest_fixture()
        source['tracks']['developer-preview']['release_id'] = '${SYSTEM_INSTANCE_ID}-release'
        artifact = source['tracks']['developer-preview']['components']['studio']['artifacts']['local-linux-x86_64']
        original = artifact.copy()
        artifact['uri'] = artifact['uri'].replace('test-system-artifacts', '${SYSTEM_ARTIFACT_BUCKET}')
        with mock.patch.object(Path, 'read_bytes', return_value=json.dumps(source).encode()):
            result = automation.source_manifest()
        self.assertEqual(result['tracks']['developer-preview']['release_id'], 'test-instance-release')
        self.assertEqual(result['tracks']['developer-preview']['components']['studio']['artifacts']['local-linux-x86_64'], original)
        self.assertIn('${SYSTEM_ARTIFACT_BUCKET}', artifact['uri'])

    def test_missing_operator_configuration_precedes_signing_or_cloud_access(self):
        names = ('SYSTEM_PROJECT_ID', 'SYSTEM_ARTIFACT_BUCKET', 'SYSTEM_STATE_BUCKET', 'SYSTEM_KMS_KEY',
                 'SYSTEM_INSTANCE_ID', 'SYSTEM_PUBLIC_ORIGIN', 'SYSTEM_VERTEX_SERVICE_ACCOUNT',
                 'SYSTEM_PROVISIONER_SERVICE_ACCOUNT')
        for name in names:
            with self.subTest(name=name), mock.patch.dict(os.environ), mock.patch.object(automation, 'run') as command:
                os.environ.pop(name)
                # Runtime constants capture operator config at import; validate_deployment
                # must see this operation's configuration before any release is signed.
                if 'standalone_release' in sys.modules:
                    del sys.modules['standalone_release']
                with mock.patch.object(sys, 'argv', ['automation', 'preflight', '--tools-dir', str(Path(native_release.__file__).parent)]):
                    with self.assertRaises(ValueError):
                        automation.main()
                command.assert_not_called()
        sys.modules.pop('standalone_release', None)

    def test_trusted_integration_requires_exact_latest_success_and_aggregate_jobs(self):
        sha, base = 'a' * 40, 'b' * 40
        good = {'id': 7, 'run_attempt': 1, 'head_sha': sha, 'event': 'pull_request',
                'path': '.github/workflows/check.yml', 'head_branch': 'codex/proposal',
                'head_repository': {'full_name': 'gethamster/oss-system'},
                'pull_requests': [{'number': 10, 'head': {'sha': sha}, 'base': {'sha': base}}],
                'status': 'completed', 'conclusion': 'success'}
        jobs = [{'name': name, 'status': 'completed', 'conclusion': 'success'}
                for name in ('system', 'studio', 'agent')]
        cases = [('success', [good], jobs, True), ('missing', [], jobs, False)]
        for field, value in [('status', 'in_progress'), ('conclusion', 'failure'),
                             ('head_sha', 'c' * 40), ('path', '.github/workflows/untrusted.yml'),
                             ('head_repository', {'full_name': 'other/repo'}), ('pull_requests', [])]:
            cases.append((field, [dict(good, **{field: value})], jobs, False))
        cases.extend([('newer pending', [good, dict(good, id=8, status='queued')], jobs, False),
                      ('missing aggregate', [good], jobs[:-1], False),
                      ('failed aggregate', [good], jobs[:-1] + [dict(jobs[-1], conclusion='failure')], False)])
        for label, runs, aggregates, expected in cases:
            with self.subTest(label=label):
                def api(repository, path):
                    return {'workflow_runs': runs} if path.startswith('actions/') else {'total_count': 0, 'state': 'pending'}
                with mock.patch.object(automation, 'api', side_effect=api), mock.patch.object(
                        automation, 'paged_items', side_effect=lambda repo, path, key: aggregates if key == 'jobs' else jobs):
                    self.assertEqual(automation.integration_ready('gethamster/oss-system', sha, 'pull_request', 10, base), expected)

    def test_trusted_integration_rejects_pending_or_failed_other_checks(self):
        sha = 'a' * 40
        run = {'id': 7, 'run_attempt': 1, 'head_sha': sha, 'event': 'pull_request', 'head_branch': 'proposal',
               'path': '.github/workflows/check.yml', 'head_repository': {'full_name': 'gethamster/oss-system'},
               'pull_requests': [{'number': 10, 'head': {'sha': sha}, 'base': {'sha': 'b' * 40}}],
               'status': 'completed', 'conclusion': 'success'}
        jobs = [{'name': name, 'status': 'completed', 'conclusion': 'success'} for name in ('system', 'studio', 'agent')]
        for check in [dict(jobs[0], status='queued'), dict(jobs[0], conclusion='failure')]:
            with self.subTest(check=check), mock.patch.object(automation, 'api', return_value={'workflow_runs': [run]}), mock.patch.object(automation, 'paged_items', side_effect=[jobs, jobs + [check]]):
                self.assertFalse(automation.integration_ready('gethamster/oss-system', sha, 'pull_request', 10, 'b' * 40))
        for state in ('pending', 'failure', 'error', 'success'):
            with self.subTest(status=state), mock.patch.object(automation, 'api', side_effect=[{'workflow_runs': [run]}, {'total_count': 1, 'state': state}]), mock.patch.object(automation, 'paged_items', side_effect=[jobs, jobs]):
                self.assertEqual(automation.integration_ready('gethamster/oss-system', sha, 'pull_request', 10, 'b' * 40), state == 'success')

    def test_proposal_retries_hold_update_base_or_merge_exact_tested_head(self):
        head, base = 'a' * 40, 'b' * 40
        branch, repository = 'codex/release-track-fixture', 'gethamster/oss-system'
        pr = {'state': 'open', 'html_url': 'https://github.com/gethamster/oss-system/pull/10',
              'head': {'sha': head, 'ref': branch, 'repo': {'full_name': repository}},
              'base': {'ref': 'main', 'repo': {'full_name': repository}}}
        expected = {'tracks': {}}
        for scenario in ('pending', 'success', 'behind', 'head changed', 'base changed', 'manifest changed', 'other files'):
            with self.subTest(scenario=scenario):
                observations = {'pr': 0, 'base': 0}
                def api(repo, path):
                    if path == 'pulls/10':
                        observations['pr'] += 1
                        return dict(pr, head=dict(pr['head'], sha='c' * 40)) if scenario == 'head changed' and observations['pr'] == 2 else pr
                    if path == 'git/ref/heads/main':
                        observations['base'] += 1
                        return {'object': {'sha': 'c' * 40 if scenario == 'base changed' and observations['base'] == 2 else base}}
                    if path.startswith('contents/'):
                        return {'encoding': 'base64', 'content': base64.b64encode(json.dumps({'changed': True} if scenario == 'manifest changed' else expected).encode()).decode()}
                    return {'status': 'diverged' if scenario == 'behind' else 'ahead'}
                files = [{'filename': 'distribution/tracks.json'}]
                if scenario == 'other files':
                    files.append({'filename': '.github/workflows/check.yml'})
                with mock.patch.object(automation, 'api', side_effect=api), mock.patch.object(automation, 'integration_ready', return_value=scenario != 'pending') as checks, mock.patch.object(automation, 'run', return_value=json.dumps([files])) as commands:
                    result = automation.advance_proposal(repository, 10, branch, expected)
                merges = [call.args for call in commands.call_args_list if call.args[:3] == ('gh', 'pr', 'merge')]
                self.assertEqual(len(merges), int(scenario == 'success'))
                self.assertEqual(result['status'], 'merged' if scenario == 'success' else 'held')
                if merges:
                    self.assertEqual(merges[0][-3:], ('--match-head-commit', head, '10'))
                    self.assertNotIn('--auto', merges[0])
                if scenario == 'behind':
                    self.assertIn('expected_head_sha=' + head, commands.call_args.args)
                    checks.assert_not_called()

    def test_existing_proposal_is_revisited_and_new_proposal_never_auto_merges(self):
        import os
        with tempfile.TemporaryDirectory() as temporary:
            previous = Path.cwd()
            try:
                os.chdir(temporary)
                Path('distribution').mkdir()
                Path('distribution/tracks.json').write_text('{"old":true}')
                candidate = Path('proposed.json')
                candidate.write_text('{"new":true}')
                existing = [{'number': 10, 'url': 'https://github.com/gethamster/oss-system/pull/10', 'state': 'OPEN'}]
                with mock.patch.object(automation, 'run', return_value=json.dumps(existing)), mock.patch.object(automation, 'advance_proposal', return_value={'status': 'held'}) as retry:
                    self.assertEqual(automation.propose(candidate, 'gethamster/oss-system'), {'status': 'held'})
                retry.assert_called_once()
                with mock.patch.object(automation, 'run', side_effect=lambda *args: '[]' if args[:3] == ('gh', 'pr', 'list') else 'proposal-url') as commands:
                    self.assertEqual(automation.propose(candidate, 'gethamster/oss-system')['status'], 'proposed')
                self.assertFalse(any(call.args[:3] == ('gh', 'pr', 'merge') for call in commands.call_args_list))
            finally:
                os.chdir(previous)

    def test_frozen_release_uses_signer_without_unrelated_main_ci_gate(self):
        argv = ['automation', 'reconcile', '--tools-dir', '/tmp/tools']
        def run(*args):
            return json.dumps({'status': 'current', 'published': False}) if 'cycle' in args else 'a' * 40
        with mock.patch.object(sys, 'argv', argv), mock.patch.object(automation, 'run', side_effect=run) as commands, mock.patch.object(automation, 'api', side_effect=AssertionError('no broad main gate')), mock.patch.object(automation, 'integration_ready', side_effect=AssertionError('no unrelated CI gate')), mock.patch.object(automation, 'pending_component', return_value=None), mock.patch.object(automation, 'publish_private_mirror') as mirror, mock.patch.object(automation, 'public_preview_visible', return_value=True), mock.patch.object(automation, 'publish_public_mirror') as public_mirror, mock.patch('builtins.print'):
            automation.main()
        self.assertTrue(any('sign' in call.args for call in commands.call_args_list))
        self.assertTrue(any('cycle' in call.args for call in commands.call_args_list))
        mirror.assert_not_called()
        public_mirror.assert_not_called()

    def test_promotion_durations_validate_before_external_access(self):
        for option in ('--preview-seconds', '--early-seconds'):
            for value in ('-1', '86401', '1.5', 'invalid'):
                with self.subTest(option=option, value=value), mock.patch.object(sys, 'argv', ['automation', 'reconcile', '--tools-dir', '/tmp/tools', option, value]), mock.patch.object(automation, 'run') as external, mock.patch('sys.stderr'):
                    with self.assertRaises((ValueError, SystemExit)):
                        automation.main()
                external.assert_not_called()

    def test_configured_promotion_durations_are_forwarded_to_sre(self):
        def run(*args):
            return json.dumps({'published': False}) if 'cycle' in args else 'a' * 40
        argv = ['automation', 'reconcile', '--tools-dir', '/tmp/tools',
                '--preview-seconds', '300', '--early-seconds', '86400']
        with mock.patch.object(sys, 'argv', argv), mock.patch.object(automation, 'run', side_effect=run) as commands, mock.patch.object(automation, 'api', return_value={'object': {'sha': 'a' * 40}}), mock.patch.object(automation, 'integration_ready', return_value=True), mock.patch.object(automation, 'pending_component', return_value=None), mock.patch('builtins.print'):
            automation.main()
        cycle = next(call.args for call in commands.call_args_list if 'cycle' in call.args)
        self.assertEqual(cycle[-4:], ('--preview-seconds', '300', '--early-seconds', '86400'))

    def test_only_explicit_lock_contention_retries_within_the_existing_budget(self):
        busy = {'status': 'held', 'reason': 'mutation_busy', 'retryable': True, 'published': False}
        permanent = {'status': 'held', 'reason': 'unqualified', 'retryable': False, 'published': False}
        for replies, expected, sleeps in [([busy, {'status': 'current', 'published': True}], 2, [5]),
                                          ([permanent], 1, []), ([busy, busy], 2, [5])]:
            with self.subTest(replies=replies):
                cycles = []
                def run(*args):
                    if 'cycle' in args:
                        cycles.append(args)
                        return json.dumps(replies[len(cycles)-1])
                    return 'a' * 40
                argv = ['automation', 'reconcile', '--tools-dir', '/tmp/tools', '--observations', '2']
                with mock.patch.object(sys, 'argv', argv), mock.patch.object(automation, 'run', side_effect=run), mock.patch.object(automation, 'api', return_value={'object': {'sha': 'a' * 40}}), mock.patch.object(automation, 'integration_ready', return_value=True), mock.patch.object(automation, 'pending_component', return_value=None), mock.patch.object(automation, 'publish_private_mirror', return_value='verified-mirror'), mock.patch.object(automation, 'public_preview_visible', return_value=True), mock.patch.object(automation, 'publish_public_mirror'), mock.patch.object(automation.time, 'sleep') as delay, mock.patch('builtins.print'):
                    automation.main()
                self.assertEqual(len(cycles), expected)
                self.assertEqual([call.args[0] for call in delay.call_args_list], sleeps)

    def test_preflight_cannot_publish_or_propose_changes(self):
        report = {'status': 'verified', 'tracks': 3, 'targets': 3,
                  'published': False, 'source_changes': False}
        def run(*args):
            if args[:3] == ('git', 'rev-parse', 'HEAD'):
                return 'a' * 40
            self.assertIn('sign', args)
            return ''
        argv = ['automation', 'preflight', '--tools-dir', '/tmp/tools']
        with mock.patch.object(sys, 'argv', argv), mock.patch.object(automation, 'run', side_effect=run) as commands, mock.patch.object(automation, 'preflight', return_value=report) as verify, mock.patch.object(automation, 'propose') as propose, mock.patch.object(automation, 'pending_component') as pending, mock.patch('builtins.print') as output:
            automation.main()
        self.assertEqual(commands.call_count, 2)
        verify.assert_called_once()
        propose.assert_not_called()
        pending.assert_not_called()
        self.assertEqual(json.loads(output.call_args.args[0]), report)

    def test_private_publication_uses_only_the_qualified_gcs_cycle(self):
        for published in (False, True):
            with self.subTest(published=published):
                def run(*args):
                    if args[:3] == ('git', 'rev-parse', 'HEAD'):
                        return 'a' * 40
                    if 'cycle' in args:
                        return json.dumps({'status': 'qualifying', 'published': published})
                    return ''
                argv = ['automation', 'reconcile', '--tools-dir', '/tmp/tools']
                with mock.patch.object(sys, 'argv', argv), mock.patch.object(automation, 'run', side_effect=run) as commands, mock.patch.object(automation, 'api', return_value={'object': {'sha': 'a' * 40}}), mock.patch.object(automation, 'integration_ready', return_value=True), mock.patch.object(automation, 'pending_component', return_value=None), mock.patch.object(automation, 'publish_private_mirror', return_value='tracks-fixture') as mirror, mock.patch.object(automation, 'public_preview_visible', return_value=True), mock.patch.object(automation, 'publish_public_mirror') as public_mirror, mock.patch('builtins.print') as output:
                    automation.main()
                result = json.loads(output.call_args.args[0])
                self.assertEqual(result['published'], published)
                self.assertEqual(result.get('publication_uri'),
                                 'gs://test-system-artifacts/channels/tracks.json' if published else None)
                self.assertFalse(any(call.args[0] == 'gh' for call in commands.call_args_list))
                cycle = next(call.args for call in commands.call_args_list if 'cycle' in call.args)
                self.assertEqual(cycle[-4:], ('--preview-seconds', '0', '--early-seconds', '0'))
                self.assertEqual(mirror.call_count, int(published))
                self.assertEqual(public_mirror.call_count, int(published))
                self.assertEqual(result.get('private_mirror'), 'tracks-fixture' if published else None)
                self.assertEqual(result.get('public_mirror'), 'https://dl.tryhamster.dev' if published else None)

    def test_private_mirror_does_not_replace_latest_and_verifies_readback(self):
        import subprocess
        raw = b'{"manifest":"accepted"}'
        downloaded = json.dumps(json.loads(raw), indent=2).encode()
        verifier = types.SimpleNamespace(verify=lambda data, key: json.loads(data),
                                         release=types.SimpleNamespace(decode=lambda data: (None, data, None)))
        metadata = json.dumps({'draft': False, 'assets': [{'name': 'tracks.json', 'size': len(raw)}]})
        responses = [subprocess.CompletedProcess([], 1, stdout='', stderr='gh: Not Found (HTTP 404)'),
                     subprocess.CompletedProcess([], 0, stdout=metadata, stderr='')]
        with tempfile.TemporaryDirectory() as temporary:
            envelope = Path(temporary) / 'general.signed.json'
            envelope.write_bytes(raw)
            def run(*args):
                if args[:2] == ('gh', 'api'):
                    return 'true'
                if args[:3] == ('gh', 'release', 'create'):
                    self.assertEqual(Path(args[-1]).name, 'tracks.json')
                    self.assertEqual(Path(args[-1]).read_bytes(), raw)
                if args[:3] == ('gh', 'release', 'download'):
                    (Path(args[-1]) / 'tracks.json').write_bytes(downloaded)
                return ''
            with mock.patch.object(automation, 'run', side_effect=run) as commands, mock.patch.object(automation.subprocess, 'run', side_effect=responses), mock.patch.object(automation.importlib, 'import_module', return_value=verifier):
                automation.publish_private_mirror(envelope, 'a' * 40, 'gethamster/oss-system', Path('/tools'), Path('/key'))
            creation = next(call.args for call in commands.call_args_list if call.args[:3] == ('gh', 'release', 'create'))
            self.assertIn('--latest=false', creation)

    def test_private_mirror_rejects_public_repository_before_writes(self):
        with mock.patch.object(automation, 'run', return_value='false') as commands, mock.patch.object(automation.subprocess, 'run') as effects:
            with self.assertRaisesRegex(RuntimeError, 'private repository'):
                automation.publish_private_mirror(Path('/missing'), 'a' * 40, 'gethamster/oss-system', Path('/tools'), Path('/key'))
            self.assertEqual(commands.call_count, 1)
            effects.assert_not_called()

    def test_private_mirror_retry_reuses_same_manifest_and_keeps_a_different_one(self):
        import subprocess
        commit = 'a' * 40
        raw = b'{"accepted":true}'
        canonical = 'tracks-' + commit
        distinct = automation.mirror_conflict_tag(commit, json.loads(raw))
        self.assertEqual(distinct, canonical + '-' + automation.mirror_manifest_digest(json.loads(raw))[:12])
        verifier = types.SimpleNamespace(verify=lambda data, key: json.loads(data))

        def metadata(body):
            return subprocess.CompletedProcess([], 0, stdout=json.dumps(
                {'draft': False, 'assets': [{'name': 'tracks.json', 'size': len(body)}]}), stderr='')

        missing = subprocess.CompletedProcess([], 1, stdout='', stderr='gh: Not Found (HTTP 404)')

        def publish(present, bodies):
            created = []
            mutations = []

            def gh_api(args, **kwargs):
                tag = args[2].rsplit('/', 1)[-1]
                if tag not in present:
                    return missing
                return metadata(bodies[tag])

            def run(*args):
                if args[:2] == ('gh', 'api'):
                    return 'true'
                if args[:2] == ('gh', 'release'):
                    mutations.append(args[2])
                if args[:3] == ('gh', 'release', 'create'):
                    created.append(args[3])
                    self.assertIn('--latest=false', args)
                    self.assertEqual(Path(args[-1]).read_bytes(), raw)
                    present.add(args[3])
                    bodies[args[3]] = raw
                if args[:3] == ('gh', 'release', 'download'):
                    (Path(args[-1]) / 'tracks.json').write_bytes(bodies[args[3]])
                return ''

            with mock.patch.object(automation, 'run', side_effect=run), mock.patch.object(
                    automation.subprocess, 'run', side_effect=gh_api), mock.patch.object(
                    automation.importlib, 'import_module', return_value=verifier):
                tag = automation.publish_private_mirror(
                    envelope, commit, 'gethamster/oss-system', Path('/tools'), Path('/key'))
            self.assertFalse(any(command in ('edit', 'delete', 'upload') for command in mutations))
            return tag, created

        with tempfile.TemporaryDirectory() as temporary:
            envelope = Path(temporary) / 'tracks.json'
            envelope.write_bytes(raw)
            self.assertEqual(automation.mirror_manifest_digest(manifest_fixture()), tracks.digest(manifest_fixture()))
            different = b'{"accepted":true,"extra":1}'
            # Same verified manifest, different bytes: reuse the commit tag.
            tag, created = publish({canonical}, {canonical: b'{\n  "accepted": true\n}\n'})
            self.assertEqual((tag, created), (canonical, []))
            # A different manifest stays immutable; the accepted one is recorded once.
            tag, created = publish({canonical}, {canonical: different})
            self.assertEqual((tag, created), (distinct, [distinct]))
            self.assertNotIn(canonical, created)
            tag, created = publish({canonical, distinct}, {canonical: different, distinct: raw})
            self.assertEqual((tag, created), (distinct, []))

    def test_private_mirror_conflict_or_access_failure_never_creates_release(self):
        import subprocess
        verifier = types.SimpleNamespace(verify=lambda data, key: json.loads(data),
                                         release=types.SimpleNamespace(decode=lambda data: (None, data, None)))
        with tempfile.TemporaryDirectory() as temporary:
            envelope = Path(temporary) / 'tracks.json'
            envelope.write_bytes(b'{"accepted":true}')
            for denied in (False, True):
                response = subprocess.CompletedProcess([], 1 if denied else 0,
                    stdout=json.dumps({'draft': False, 'assets': [{'name': 'tracks.json', 'size': 18}]}),
                    stderr='gh: Forbidden (HTTP 403)' if denied else '')
                def run(*args):
                    if args[:2] == ('gh', 'api'):
                        return 'true'
                    if args[:3] == ('gh', 'release', 'download'):
                        (Path(args[-1]) / 'tracks.json').write_bytes(b'{"accepted":false}')
                    return ''
                with mock.patch.object(automation, 'run', side_effect=run) as commands, mock.patch.object(automation.subprocess, 'run', return_value=response), mock.patch.object(automation.importlib, 'import_module', return_value=verifier):
                    with self.assertRaisesRegex(RuntimeError, 'inspect' if denied else 'conflicts'):
                        automation.publish_private_mirror(envelope, 'a' * 40, 'gethamster/oss-system', Path('/tools'), Path('/key'))
                self.assertFalse(any(call.args[:3] == ('gh', 'release', 'create') for call in commands.call_args_list))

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

    def test_outbox_missing_is_distinct_from_access_failure(self):
        with mock.patch.object(native_release, 'Storage') as storage:
            storage.return_value.get.return_value = None
            self.assertIsNone(automation.pending_component(Path('/tmp'), Path('/tmp')))
            storage.return_value.get.assert_called_once_with(
                'gs://test-system-artifacts/channels/component-events.json')
            storage.return_value.get.side_effect = RuntimeError('Permission denied')
            with self.assertRaisesRegex(RuntimeError, 'Permission denied'):
                automation.pending_component(Path('/tmp'), Path('/tmp'))

    def test_outbox_cannot_fetch_a_foreign_or_mutable_object(self):
        index = {'schema_version': 1, 'components': {'studio': {'uri': 'gs://foreign/file', 'sha256': 'a' * 64, 'bytes': 1}}}
        with mock.patch.object(native_release, 'Storage') as storage:
            storage.return_value.get.return_value = (json.dumps(index).encode(), 7, {})
            with self.assertRaises(ValueError):
                automation.pending_component(Path('/tmp'), Path('/tmp'))


class SourceComparisonTests(unittest.TestCase):
    def test_excludes_only_balanced_trailing_test_module(self):
        source='const VALUE: u8 = 1;\n#[cfg(test)]\nmod tests {\n fn fixture() { let json = r##"{ \" }"##; let c=\'}\'; /* { /* nested */ } */ }\n}\n'
        self.assertEqual(automation.production_prefix(source),'const VALUE: u8 = 1;')
        for suffix in ('const VALUE_TWO: u8 = 2;','fn later() {}','#[cfg(not(test))] fn later() {}'):
            with self.subTest(suffix=suffix),self.assertRaises(ValueError):
                automation.production_prefix(source+suffix)

    def test_ambiguous_or_unclosed_test_suffix_fails_closed(self):
        for source in ('#[cfg(test)]\nmod tests {', '#[cfg(test)]\nmod tests {}\n#[cfg(test)]\nmod tests {}'):
            with self.subTest(source=source),self.assertRaises(ValueError):
                automation.production_prefix(source)

    def test_attribute_text_in_production_comment_is_not_a_test_module(self):
        source='fn active() { /*\n#[cfg(test)]\nmod tests {\n*/\n let production = 1;\n}\n'
        with self.assertRaises(ValueError):
            automation.production_prefix(source)


class SmokeWorkflowTests(unittest.TestCase):
    def setUp(self):
        import track_rollout
        self.rollout=track_rollout
        self.manifest=manifest_fixture()
        self.track='developer-preview'
        self.entry=self.manifest['tracks'][self.track]
        self.digest=tracks.digest(self.entry)
        self.temp=tempfile.TemporaryDirectory();self.addCleanup(self.temp.cleanup)
        self.directory=Path(self.temp.name)
        self.payload=self.directory/'payload.json';self.payload.write_bytes(tracks.encoded(self.manifest))
        self.result={'digest':self.digest,'destination':self.track}
        self.storage=mock.Mock()
        self.storage.get.side_effect=lambda uri: (b'signed root',1,{}) if uri==self.rollout.snapshot_uri(self.digest) else None
        self.workflow=dict(head_sha='a'*40,head_branch='main',path='.github/workflows/release-tracks.yml',head_repository={'full_name':'gethamster/oss-system'})
        self.env=dict(GITHUB_RUN_ID='123',GITHUB_REF='refs/heads/main',GITHUB_WORKFLOW_REF='gethamster/oss-system/.github/workflows/release-tracks.yml@refs/heads/main')

    def call(self,output='test result: ok. 1 passed; 0 failed;',resolved=None,wrong_source=False):
        metadata=mock.Mock()
        spec=types.SimpleNamespace(loader=types.SimpleNamespace(exec_module=lambda module:None))
        def sign(payload,key,target,validator):
            validator(json.loads(payload.read_bytes()));target.write_bytes(b'local signed smoke')
        def command(*args):
            if args[:2]==('git','show'):
                return 'different source' if wrong_source else Path(args[2].split(':',1)[1]).read_text()
            return json.dumps(resolved or {'manifest_digest':self.digest,'release':self.entry})
        with mock.patch.dict('os.environ',self.env), mock.patch.object(self.rollout.release,'Storage',return_value=self.storage), mock.patch.object(self.rollout,'verify',return_value=self.manifest), mock.patch.object(automation,'api',return_value=self.workflow), mock.patch.object(automation.importlib.util,'spec_from_file_location',return_value=spec), mock.patch.object(automation.importlib.util,'module_from_spec',return_value=types.SimpleNamespace(verify_targets=metadata)), mock.patch.object(automation,'run',side_effect=command) as run, mock.patch.object(automation.subprocess,'check_output',return_value=output) as tests, mock.patch.object(self.rollout.release,'sign',side_effect=sign) as signer:
            automation.smoke_candidate(self.payload,self.result,self.directory/'key.pem',ROOT/'scripts',self.directory,'a'*40,'gethamster/oss-system')
        return metadata,run,tests,signer

    def test_exact_signed_metadata_and_real_consumer_test_precede_attestation(self):
        metadata,run,tests,signer=self.call()
        metadata.assert_called_once()
        self.assertEqual(run.call_count,len(self.rollout.track_smoke.required_targets(self.entry))+2)
        self.assertIn('--ignored',tests.call_args.args[0]);self.assertIn('--exact',tests.call_args.args[0])
        self.assertEqual(tests.call_args.kwargs['env']['SYSTEM_RELEASE_SMOKE_EXPECTED_DIGEST'],self.digest)
        signer.assert_called_once();self.storage.immutable.assert_called_once()
        receipt=json.loads((self.directory/(self.digest+'-smoke.json')).read_bytes())
        self.assertEqual(receipt['workflow_run_id'],123)
        self.assertEqual(set(receipt['targets']),self.rollout.track_smoke.required_targets(self.entry))
        self.assertTrue(all('feature-defaults' in value['checks'] for value in receipt['targets'].values()))

    def test_tenant_baseline_is_smoked_before_staging_and_reused_after_enrollment(self):
        result = dict(stage='developer-preview', digest=self.digest, candidate={})
        events = []
        def run(*args):
            if 'sign-candidate' in args:
                Path(args[args.index('--envelope') + 1]).write_bytes(b'signed baseline')
            self.assertIn('--tenant-only', args)
        def invoke():
            return automation.stage_tenant_baseline(result, self.payload, self.directory/'key.pem',
                ROOT/'scripts', self.directory, 'a'*40, 'gethamster/oss-system', self.rollout, self.storage)
        with mock.patch.object(automation, 'run', side_effect=run) as commands, \
                mock.patch.object(self.rollout, 'verify', return_value=self.manifest), \
                mock.patch.object(self.rollout, 'snapshot'), \
                mock.patch.object(automation, 'smoke_candidate', side_effect=lambda *args: events.append('smoke')) as smoke, \
                mock.patch.object(automation.release_production_tests, 'retry_mutation',
                                  side_effect=lambda *args, **kwargs: events.append('stage') or {'baseline_repair': {'tenant_only': True}}) as stage:
            self.assertTrue(invoke()['candidate']['baseline_repair']['tenant_only'])
            self.assertEqual(events, ['smoke', 'stage'])
            self.assertTrue(stage.call_args.kwargs['tenant_only'])
            smoke.side_effect = ValueError('smoke failed')
            stage.reset_mock()
            with self.assertRaisesRegex(ValueError, 'smoke failed'):
                invoke()
            stage.assert_not_called()
            for record in ({'baseline_repair': {'tenant_only': True}},
                           {'production_test': {'stages': {'developer-preview': {}}}}):
                result['candidate'] = record
                commands.reset_mock()
                self.assertIs(invoke(), result)
                commands.assert_not_called()

    def test_missing_test_wrong_resolution_or_untrusted_workflow_cannot_attest(self):
        for mutation in ('zero-tests','wrong-digest','wrong-head','wrong-ref','missing-root','wrong-source'):
            with self.subTest(mutation=mutation):
                self.setUp()
                if mutation=='wrong-head':self.workflow['head_sha']='b'*40
                if mutation=='wrong-ref':self.env['GITHUB_REF']='refs/pull/1/merge'
                if mutation=='missing-root':self.storage.get.side_effect=lambda uri:None
                with self.assertRaises(ValueError):
                    self.call(output='test result: ok. 0 passed;' if mutation=='zero-tests' else 'test result: ok. 1 passed;',resolved={'manifest_digest':'e'*64,'release':self.entry} if mutation=='wrong-digest' else None,wrong_source=mutation=='wrong-source')
                self.storage.immutable.assert_not_called()

    def test_reconcile_consumes_smoke_required_without_proposing_untested_payload(self):
        calls=[]
        def run(*args):
            if args[:3]==('git','rev-parse','HEAD'):return 'a'*40
            if 'cycle' in args:
                calls.append(args)
                if len(calls)==1:
                    output=Path(args[args.index('--output')+1]);output.write_bytes(self.payload.read_bytes())
                    return json.dumps(dict(status='smoke-required',digest=self.digest,destination=self.track,published=False))
                return json.dumps(dict(status='qualifying',published=False))
            return ''
        argv=['automation','reconcile','--tools-dir','/tmp/tools']
        with mock.patch.object(sys,'argv',argv),mock.patch.object(automation,'run',side_effect=run),mock.patch.object(automation,'api',return_value={'object':{'sha':'a'*40}}),mock.patch.object(automation,'integration_ready',return_value=True),mock.patch.object(automation,'pending_component',return_value=None),mock.patch.object(automation,'smoke_candidate') as smoke,mock.patch.object(automation,'propose') as propose,mock.patch('builtins.print'):
            automation.main()
        smoke.assert_called_once();propose.assert_not_called()
        self.assertEqual(len(calls),2)

    def test_current_or_held_cycle_exits_without_burning_observation_budget(self):
        for state in ('current','held'):
            calls=[]
            def run(*args):
                if 'cycle' in args:
                    calls.append(args)
                    return json.dumps(dict(status=state,published=False))
                return 'a'*40
            argv=['automation','reconcile','--tools-dir','/tmp/tools','--observations','32']
            with mock.patch.object(sys,'argv',argv),mock.patch.object(automation,'run',side_effect=run),mock.patch.object(automation,'api',return_value={'object':{'sha':'a'*40}}),mock.patch.object(automation,'integration_ready',return_value=True),mock.patch.object(automation,'pending_component',return_value=None),mock.patch.object(automation.time,'sleep',side_effect=AssertionError('idle must exit')),mock.patch('builtins.print'):
                automation.main()
            self.assertEqual(len(calls),1)


if __name__ == '__main__':
    unittest.main()
