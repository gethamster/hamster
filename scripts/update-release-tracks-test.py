#!/usr/bin/env python3
"""Exercise authenticated publication proposal semantics without external writes."""
import copy
import importlib.util
import json
from pathlib import Path
import sys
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
    def test_public_upload_waits_for_qualified_publication(self):
        for published in (False, True):
            with self.subTest(published=published):
                def run(*args):
                    if args[:3] == ('git', 'rev-parse', 'HEAD'):
                        return 'a' * 40
                    if 'cycle' in args:
                        return json.dumps({'status': 'qualifying', 'published': published})
                    return ''
                argv = ['automation', 'reconcile', '--tools-dir', '/tmp/tools', '--canaries', '/tmp/canaries.json']
                with mock.patch.object(sys, 'argv', argv), mock.patch.object(automation, 'run', side_effect=run), mock.patch.object(automation, 'pending_component', return_value=None), mock.patch.object(automation, 'publish_public') as upload, mock.patch('builtins.print'):
                    automation.main()
                self.assertEqual(upload.call_count, int(published))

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
