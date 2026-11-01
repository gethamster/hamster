#!/usr/bin/env python3
"""Exercise authenticated publication proposal semantics without external writes."""
import copy
import importlib.util
import json
from pathlib import Path
import sys
import tempfile
import types
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, sys.argv.pop(1))
from track_rollout import tracks

spec = importlib.util.spec_from_file_location('proposal', ROOT / 'scripts/update-release-tracks.py')
proposal = importlib.util.module_from_spec(spec)
spec.loader.exec_module(proposal)
automation_spec = importlib.util.spec_from_file_location('automation', ROOT / 'scripts/release-track-automation.py')
automation = importlib.util.module_from_spec(automation_spec)
automation_spec.loader.exec_module(automation)


class PublicationTests(unittest.TestCase):
    def setUp(self):
        self.manifest = tracks.parse((ROOT / 'distribution/tracks.json').read_bytes())
        preview = self.manifest['tracks']['developer-preview']
        self.component = copy.deepcopy(preview['components']['studio'])
        self.component['version'] = '0.2.0'
        self.component['source_commit'] = 'a' * 40
        for artifact in self.component['artifacts'].values():
            artifact['sha256'] = 'b' * 64
        self.event = {'schema_version': 1, 'component': 'studio',
                      'expected_component_sha256': tracks.digest(preview['components']['studio']),
                      'release': self.component,
                      'targets': {key: copy.deepcopy(preview['targets'][key]) for key in self.component['artifacts']}}
        for target in self.event['targets'].values():
            target['manifest']['sha256'] = 'c' * 64

    def test_changes_one_component_and_only_preview(self):
        updated = proposal.propose(self.manifest, self.event, tracks)
        self.assertEqual(updated['tracks']['general-release'], self.manifest['tracks']['general-release'])
        self.assertEqual(updated['tracks']['early-release'], self.manifest['tracks']['early-release'])
        self.assertEqual(updated['tracks']['developer-preview']['components']['agent'], self.manifest['tracks']['developer-preview']['components']['agent'])
        self.assertEqual(updated['tracks']['developer-preview']['components']['studio'], self.component)
        self.assertEqual(updated['tracks']['developer-preview']['generation'], self.manifest['tracks']['developer-preview']['generation'] + 1)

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
        target = next(iter(self.event['targets']))
        selected = self.manifest['tracks']['developer-preview']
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


class AutomationTests(unittest.TestCase):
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
                argv = ['automation', 'reconcile', '--tools-dir', '/tmp/tools', '--canaries', '/tmp/canaries.json']
                with mock.patch.object(sys, 'argv', argv), mock.patch.object(automation, 'run', side_effect=run) as commands, mock.patch.object(automation, 'pending_component', return_value=None), mock.patch.object(automation, 'publish_private_mirror', return_value='tracks-fixture') as mirror, mock.patch('builtins.print') as output:
                    automation.main()
                result = json.loads(output.call_args.args[0])
                self.assertEqual(result['published'], published)
                self.assertEqual(result.get('publication_uri'),
                                 'gs://oss-foundry-system-artifacts/channels/tracks.json' if published else None)
                self.assertFalse(any(call.args[0] == 'gh' for call in commands.call_args_list))
                self.assertEqual(mirror.call_count, int(published))
                self.assertEqual(result.get('private_mirror'), 'tracks-fixture' if published else None)

    def test_private_mirror_does_not_replace_latest_and_verifies_readback(self):
        import subprocess
        raw = b'{"manifest":"accepted"}'
        verifier = types.SimpleNamespace(verify=lambda data, key: json.loads(data),
                                         release=types.SimpleNamespace(decode=lambda data: (None, data, None)))
        metadata = json.dumps({'draft': False, 'assets': [{'name': 'tracks.json', 'size': len(raw)}]})
        responses = [subprocess.CompletedProcess([], 1, stdout='', stderr='gh: Not Found (HTTP 404)'),
                     subprocess.CompletedProcess([], 0, stdout=metadata, stderr='')]
        with tempfile.TemporaryDirectory() as temporary:
            envelope = Path(temporary) / 'tracks.json'
            envelope.write_bytes(raw)
            def run(*args):
                if args[:2] == ('gh', 'api'):
                    return 'true'
                if args[:3] == ('gh', 'release', 'download'):
                    (Path(args[-1]) / 'tracks.json').write_bytes(raw)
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

    def test_private_event_fetch_binds_exact_object_generation_and_hash(self):
        import hashlib
        data = b'{"signed":"event"}'
        digest = hashlib.sha256(data).hexdigest()
        uri = f'gs://oss-foundry-system-artifacts/releases/component-events/{digest}.json'
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            def copy(args, **kwargs):
                self.assertEqual(args[3], uri + '#7')
                self.assertEqual(args[-2:], ['--project', 'oss-foundry'])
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
                    'gs://oss-foundry-system-artifacts/channels/event.json',
                    'gs://oss-foundry-system-artifacts/releases/component-events/' + 'a' * 64 + '.json#7']:
            with self.subTest(uri=uri), mock.patch.object(proposal.subprocess, 'check_output') as access:
                with self.assertRaises(ValueError):
                    proposal.fetch_event(uri, Path('/tmp'))
                access.assert_not_called()

    def test_outbox_missing_is_distinct_from_access_failure(self):
        import subprocess
        missing = subprocess.CompletedProcess([], 1, stdout=b'', stderr=b'No URLs matched')
        denied = subprocess.CompletedProcess([], 1, stdout=b'', stderr=b'Permission denied')
        with mock.patch.object(automation.subprocess, 'run', return_value=missing):
            self.assertIsNone(automation.pending_component(Path('/tmp'), Path('/tmp')))
        with mock.patch.object(automation.subprocess, 'run', return_value=denied):
            with self.assertRaises(RuntimeError):
                automation.pending_component(Path('/tmp'), Path('/tmp'))

    def test_outbox_cannot_fetch_a_foreign_or_mutable_object(self):
        import subprocess
        index = {'schema_version': 1, 'components': {'studio': {'uri': 'gs://foreign/file', 'sha256': 'a' * 64, 'bytes': 1}}}
        response = subprocess.CompletedProcess([], 0, stdout=json.dumps(index).encode(), stderr=b'')
        with mock.patch.object(automation.subprocess, 'run', return_value=response):
            with self.assertRaises(ValueError):
                automation.pending_component(Path('/tmp'), Path('/tmp'))


if __name__ == '__main__':
    unittest.main()
