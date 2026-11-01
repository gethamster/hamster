#!/usr/bin/env python3
"""Exercise authenticated publication proposal semantics without external writes."""
import copy
import base64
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

    def test_main_gate_uses_integration_without_waiting_for_its_own_publisher(self):
        sha = 'a' * 40
        run = {'id': 7, 'run_attempt': 1, 'head_sha': sha, 'event': 'push', 'head_branch': 'main',
               'path': '.github/workflows/check.yml', 'head_repository': {'full_name': 'gethamster/oss-system'},
               'status': 'completed', 'conclusion': 'success'}
        jobs = [{'name': name, 'status': 'completed', 'conclusion': 'success'} for name in ('system', 'studio', 'agent')]
        with mock.patch.object(automation, 'api', return_value={'workflow_runs': [run]}) as api, mock.patch.object(automation, 'paged_items', return_value=jobs) as pages:
            self.assertTrue(automation.integration_ready('gethamster/oss-system', sha, 'push'))
        self.assertEqual(api.call_count, 1)
        self.assertEqual(pages.call_count, 1)
        self.assertEqual(pages.call_args.args[-1], 'jobs')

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

    def test_unverified_main_holds_before_signing_or_publication(self):
        for trusted, current in [(False, True), (True, False)]:
            with self.subTest(trusted=trusted, current=current):
                argv = ['automation', 'reconcile', '--tools-dir', '/tmp/tools', '--canaries', '/tmp/canaries.json']
                with mock.patch.object(sys, 'argv', argv), mock.patch.object(automation, 'run', return_value='a' * 40) as commands, mock.patch.object(automation, 'api', return_value={'object': {'sha': ('a' if current else 'b') * 40}}), mock.patch.object(automation, 'integration_ready', return_value=trusted), mock.patch.object(automation, 'pending_component', return_value=None), mock.patch.object(automation, 'publish_private_mirror') as mirror, mock.patch('builtins.print') as output:
                    automation.main()
                self.assertEqual(commands.call_count, 1)
                mirror.assert_not_called()
                self.assertEqual(json.loads(output.call_args.args[0])['status'], 'held')

    def test_promotion_durations_validate_before_external_access(self):
        for option in ('--preview-seconds', '--early-seconds'):
            for value in ('0', '-1', '86401', '1.5', 'invalid'):
                with self.subTest(option=option, value=value), mock.patch.object(sys, 'argv', ['automation', 'reconcile', '--tools-dir', '/tmp/tools', option, value]), mock.patch.object(automation, 'run') as external, mock.patch('sys.stderr'):
                    with self.assertRaises((ValueError, SystemExit)):
                        automation.main()
                external.assert_not_called()

    def test_configured_promotion_durations_are_forwarded_to_sre(self):
        def run(*args):
            return json.dumps({'published': False}) if 'cycle' in args else 'a' * 40
        argv = ['automation', 'reconcile', '--tools-dir', '/tmp/tools', '--canaries', '/tmp/canaries.json',
                '--preview-seconds', '1', '--early-seconds', '86400']
        with mock.patch.object(sys, 'argv', argv), mock.patch.object(automation, 'run', side_effect=run) as commands, mock.patch.object(automation, 'api', return_value={'object': {'sha': 'a' * 40}}), mock.patch.object(automation, 'integration_ready', return_value=True), mock.patch.object(automation, 'pending_component', return_value=None), mock.patch('builtins.print'):
            automation.main()
        cycle = next(call.args for call in commands.call_args_list if 'cycle' in call.args)
        self.assertEqual(cycle[-4:], ('--preview-seconds', '1', '--early-seconds', '86400'))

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
                with mock.patch.object(sys, 'argv', argv), mock.patch.object(automation, 'run', side_effect=run) as commands, mock.patch.object(automation, 'api', return_value={'object': {'sha': 'a' * 40}}), mock.patch.object(automation, 'integration_ready', return_value=True), mock.patch.object(automation, 'pending_component', return_value=None), mock.patch.object(automation, 'publish_private_mirror', return_value='tracks-fixture') as mirror, mock.patch('builtins.print') as output:
                    automation.main()
                result = json.loads(output.call_args.args[0])
                self.assertEqual(result['published'], published)
                self.assertEqual(result.get('publication_uri'),
                                 'gs://oss-foundry-system-artifacts/channels/tracks.json' if published else None)
                self.assertFalse(any(call.args[0] == 'gh' for call in commands.call_args_list))
                cycle = next(call.args for call in commands.call_args_list if 'cycle' in call.args)
                self.assertEqual(cycle[-4:], ('--preview-seconds', '300', '--early-seconds', '1800'))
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
