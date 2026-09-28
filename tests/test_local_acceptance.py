import importlib.util
import json
from pathlib import Path
import sys
import tempfile
import time
import unittest
import uuid
from unittest.mock import patch

SCRIPTS = Path(__file__).parents[1] / 'scripts'
sys.path.insert(0, str(SCRIPTS))
import local_acceptance as acceptance


class LocalAcceptanceTest(unittest.TestCase):
    def driver(self, root):
        credentials = {'scope': 'local', 'human': 'never-print-this-secret',
                       'signals': 'secret-signals', 'bridge': {'hello': 'secret-bridge'}}
        (root / 'credentials.json').write_text(json.dumps(credentials))
        driver = acceptance.Acceptance(root, 'test-round')
        driver.project_id = lambda project: {'hello': '11111111-1111-1111-1111-111111111111'}[project]
        driver.receipt['projects']['hello'] = {'run_id': 'run-1'}
        return driver

    def test_aggregate_verification_requires_foundry_promotion_and_every_project_release(self):
        with tempfile.TemporaryDirectory() as temp:
            driver = self.driver(Path(temp))
            foundry = {'component_promotion_verified': True,
                       'stages': [{'stage': 'local_component_promoted',
                                   'artifact_digest': 'signals@sha256:'+'f'*64}]}
            pins = {'images': {'signals': 'signals@sha256:'+'f'*64}}
            with self.assertRaisesRegex(ValueError, 'missing released stage'):
                driver.verify_aggregate_evidence(foundry, pins)
            for project in acceptance.PROJECTS:
                driver.receipt['projects'][project] = {'run_id': project+'-run',
                    'commit_sha': 'a'*40, 'tree_sha': 'b'*40,
                    'artifact_digest': f'registry:5000/local/{project}@sha256:'+'c'*64,
                    'merge_commit_sha': 'd'*40}
                driver.receipt['stages'].extend([
                    {'stage': stage, 'run_id': project+'-run'} for stage in
                    ('worker_completed', 'preview_verified', 'feedback',
                     'feedback_revision_scheduled', 'worker_completed',
                     'preview_verified', 'released')])
                driver.receipt.setdefault('build_measurements', {})[project] = [
                    {'measurement': 'first_checkpoint', 'wall_seconds': 5,
                     'built_commit': 'e'*40},
                    {'measurement': 'subsequent_checkpoint', 'wall_seconds': 2,
                     'built_commit': 'a'*40}]
            driver.verify_aggregate_evidence(foundry, pins)
            driver.receipt['projects']['notes']['merge_commit_sha'] = 'a'*40
            with self.assertRaisesRegex(ValueError, 'merge commit'):
                driver.verify_aggregate_evidence(foundry, pins)
            driver.receipt['projects']['notes']['merge_commit_sha'] = 'd'*40
            pins['images']['signals'] = 'other@sha256:'+'e'*64
            with self.assertRaisesRegex(ValueError, 'Signals pin'):
                driver.verify_aggregate_evidence(foundry, pins)

    def test_cross_project_bridge_grant_must_be_denied(self):
        with tempfile.TemporaryDirectory() as temp:
            driver = self.driver(Path(temp))
            driver.credentials['bridge']['calculator'] = 'other-project-token'
            driver.project_id = lambda project: {'hello': 'hello-id', 'calculator': 'calculator-id'}[project]
            with patch.object(driver, 'request', side_effect=ValueError('HTTP stage held: status 401')):
                driver.verify_cross_project_denial('hello', 'calculator')
            with patch.object(driver, 'request', return_value={'status': 'succeeded'}):
                with self.assertRaisesRegex(ValueError, 'cross-project Bridge grant'):
                    driver.verify_cross_project_denial('hello', 'calculator')

    def test_seeds_are_independent_and_never_replace_dirty_work(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            source = root / 'source'; source.mkdir()
            (source / 'Cargo.toml').write_text('[package]\nname="hello"\n')
            recipe = root / 'recipe'; recipe.write_text('FROM scratch\n')
            repo = root / 'repo'
            commit = acceptance.seed_repository(repo, source, recipe)
            self.assertEqual(acceptance.git(repo, 'branch', '--show-current'), 'main')
            self.assertEqual((repo / 'Dockerfile').read_text(), 'FROM scratch\n')
            self.assertEqual(acceptance.seed_repository(repo, source, recipe), commit)
            (repo / 'Cargo.toml').write_text('dirty')
            with self.assertRaisesRegex(ValueError, 'uncommitted'):
                acceptance.seed_repository(repo, source, recipe)

    def test_receipt_whitelist_drops_proofs_tokens_and_model_content(self):
        with tempfile.TemporaryDirectory() as temp:
            driver = self.driver(Path(temp))
            with patch.object(driver, 'request', return_value={'id': 'observation-1'}) as request:
                driver.record('hello', 'submitted', 0, {'run_id': 'run-1',
                    'token': 'secret', 'signature_hex': 'proof', 'message': 'private output'})
            data = driver.receipt_path.read_text()
            for secret in ('never-print', 'secret', 'proof', 'private output'):
                self.assertNotIn(secret, data)
            self.assertIn('observation-1', data)
            self.assertEqual(request.call_args.kwargs['extra_headers']['X-Tenant-ID'], 'local')
            self.assertFalse(driver.receipt['end_to_end_verified'])

    def test_submission_replay_must_keep_run_and_branch(self):
        with tempfile.TemporaryDirectory() as temp:
            driver = self.driver(Path(temp))
            with patch.object(driver, 'request', side_effect=[
                    {'run_id': 'one', 'branch_ref': 'refs/heads/horde/one'},
                    {'run_id': 'two', 'branch_ref': 'refs/heads/horde/two'}]):
                with self.assertRaisesRegex(ValueError, 'replay'):
                    driver.submit('hello')
            self.assertEqual(driver.receipt['submission_keys']['hello'],
                             'test-round-hello-direct-v1')
            self.assertTrue(driver.receipt_path.exists())

    def test_direct_submission_key_persists_before_first_request(self):
        with tempfile.TemporaryDirectory() as temp:
            driver = self.driver(Path(temp))
            with patch.object(driver, 'request', side_effect=OSError('lost response')) as request:
                with self.assertRaises(OSError):
                    driver.submit('hello')
            path = request.call_args.args[2]
            self.assertTrue(path.endswith('/test-round-hello-direct-v1'))
            replay = self.driver(Path(temp))
            with patch.object(replay, 'request', side_effect=OSError('still lost')) as request:
                with self.assertRaises(OSError):
                    replay.submit('hello')
            self.assertEqual(request.call_args.args[2], path)

    def test_checkpoint_holds_wrong_source_and_cross_project_artifacts(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp); driver = self.driver(root)
            driver.receipt['projects']['hello'].update(head_sha='a'*40, tree_sha='b'*40,
                                                       expected_main_head='c'*40)
            build = root / 'build.json'
            payload = {'built_commit': 'd'*40, 'tree_sha': 'b'*40, 'platform': 'linux/arm64',
                       'image': 'registry:5000/local/hello@sha256:'+'e'*64}
            build.write_text(json.dumps(payload))
            with patch.object(driver, 'bridge') as bridge:
                with self.assertRaisesRegex(ValueError, 'integrated'):
                    driver.checkpoint('hello', build)
                bridge.assert_not_called()
            payload['built_commit'] = 'a'*40
            payload['image'] = 'registry:5000/local/notes@sha256:'+'e'*64
            build.write_text(json.dumps(payload))
            with patch.object(driver, 'bridge') as bridge:
                with self.assertRaisesRegex(ValueError, 'another registry or project'):
                    driver.checkpoint('hello', build)
                bridge.assert_not_called()

    def test_valid_checkpoint_uses_signed_delivery_then_publish(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp); driver = self.driver(root)
            driver.receipt['projects']['hello'].update(head_sha='a'*40, tree_sha='b'*40,
                                                       expected_main_head='c'*40)
            build = root / 'build.json'
            build.write_text(json.dumps({'built_commit': 'a'*40, 'tree_sha': 'b'*40,
                'platform': 'linux/arm64', 'image': 'registry:5000/local/hello@sha256:'+'e'*64}))
            with patch.object(driver, 'bridge', return_value={'validation_id': 'validation-1'}) as bridge, patch.object(driver, 'request', return_value={'id': 'observation'}):
                driver.checkpoint('hello', build)
            self.assertEqual([call.args[1] for call in bridge.call_args_list], ['run_checkpoint', 'run_publish'])
            self.assertEqual(bridge.call_args_list[0].args[2]['validation'], ['cargo', 'test', '--locked'])
            self.assertNotIn('signature', driver.receipt_path.read_text())

    def test_agent_reads_stream_only_after_accepted_session_and_extracts_wrapped_run(self):
        with tempfile.TemporaryDirectory() as temp:
            driver = self.driver(Path(temp))
            from unittest.mock import MagicMock
            response = MagicMock()
            response.__enter__.return_value = response
            events = [
                {'type': 'action.result', 'data': {'status': 'completed', 'result': {
                    'toolName': 'submit_run', 'output': {'run': {
                        'run_id': 'real-run', 'branch_ref': 'refs/heads/horde/real-run',
                        'private_content': 'must-not-be-recorded'}}}}},
                {'type': 'turn.completed', 'data': {'message': 'must-not-be-recorded'}},
            ]
            response.read.return_value = ('\n'.join(json.dumps(event) for event in events)).encode()
            with patch.object(driver, 'request', side_effect=[{'sessionId': 'session-1'}, {'id': 'obs1'}, {'id': 'obs2'}]) as request, patch.object(acceptance.urllib.request, 'urlopen', return_value=response) as stream:
                driver.agent('hello', 1)
            self.assertEqual(request.call_args_list[0].args[:3], ('POST', 0, '/eve/v1/session'))
            self.assertIn('/session/session-1/stream?', stream.call_args.args[0].full_url)
            self.assertEqual(driver.receipt['projects']['hello']['run_id'], 'real-run')
            self.assertNotIn('must-not-be-recorded', driver.receipt_path.read_text())
            self.assertFalse(driver.receipt['end_to_end_verified'])

    def test_sandbox_publisher_scopes_projects_and_foundry_component(self):
        import uuid
        path = Path(__file__).parents[1] / 'examples/local-projects/publish_inside.py'
        spec = importlib.util.spec_from_file_location('publisher_inside', path)
        publisher = importlib.util.module_from_spec(spec); spec.loader.exec_module(publisher)
        def request(scope, slug, component=None):
            return {'scope': scope, 'project_slug': slug, 'run_id': 'run-1',
                    'project_id': str(uuid.uuid5(uuid.NAMESPACE_URL, f'https://horde.sh/installations/{scope}/projects/{slug}')),
                    'component': component}
        self.assertEqual(publisher.validate_request(request('local', 'hello'))[:2], ('local', 'hello'))
        self.assertEqual(publisher.validate_request(request('foundry', 'system', 'signals'))[:4],
                         ('foundry', 'system', request('foundry', 'system')['project_id'], 'signals'))
        for payload in (request('foundry', 'hello'), request('local', 'system', 'signals'),
                        request('foundry', 'system', 'discover'),
                        {**request('local', 'hello'), 'project_id': request('local', 'notes')['project_id']},
                        {**request('local', 'hello'), 'dockerfile': '../Dockerfile'}):
            with self.assertRaises(ValueError): publisher.validate_request(payload)

    def test_new_artifact_requires_fresh_scoped_admission_but_reuse_does_not(self):
        path = Path(__file__).parents[1] / 'examples/local-projects/publish_inside.py'
        spec = importlib.util.spec_from_file_location('publisher_inside_admission', path)
        publisher = importlib.util.module_from_spec(spec); spec.loader.exec_module(publisher)
        request = {'scope': 'local'}
        publisher.require_new_build_admission(request, already_published=True)
        with self.assertRaisesRegex(ValueError, 'fresh scoped registry admission'):
            publisher.require_new_build_admission(request, already_published=False)
        request['registry_admission'] = {'scope': 'foundry', 'admitted': True, 'checked_at': time.time()}
        with self.assertRaises(ValueError):
            publisher.require_new_build_admission(request, already_published=False)
        request['registry_admission'] = {'scope': 'local', 'admitted': True, 'checked_at': time.time()-61}
        with self.assertRaises(ValueError):
            publisher.require_new_build_admission(request, already_published=False)
        request['registry_admission']['checked_at'] = time.time()
        publisher.require_new_build_admission(request, already_published=False)

    def test_failed_push_cached_image_cannot_skip_registry_admission(self):
        path = Path(__file__).parents[1] / 'examples/local-projects/publish_inside.py'
        spec = importlib.util.spec_from_file_location('publisher_inside_push_retry', path)
        publisher = importlib.util.module_from_spec(spec); spec.loader.exec_module(publisher)
        tag = 'registry:5000/local/hello:git-'+'a'*40+'-b'*16
        digest = 'sha256:'+'c'*64
        cached_image = {'RepoDigests': []}  # local build exists, prior push failed
        self.assertFalse(publisher.published_reuse(tag, cached_image, None))
        self.assertFalse(publisher.published_reuse(tag, cached_image, digest))
        with self.assertRaisesRegex(ValueError, 'fresh scoped registry admission'):
            publisher.require_new_build_admission({'scope': 'local'},
                                                   publisher.published_reuse(tag, cached_image, None))
        pushed_image = {'RepoDigests': ['registry:5000/local/hello@'+digest]}
        self.assertTrue(publisher.published_reuse(tag, pushed_image, digest))
        self.assertFalse(publisher.published_reuse(tag, pushed_image, 'sha256:'+'d'*64))
        with patch.object(publisher, 'image_metadata', side_effect=[cached_image, pushed_image]) as inspect, \
             patch.object(publisher, 'registry_digest', return_value=digest), \
             patch.object(publisher, 'invoke', return_value='') as invoke:
            metadata, registry_digest = publisher.publication_state(tag)
        self.assertEqual((metadata, registry_digest), (pushed_image, digest))
        self.assertEqual(inspect.call_count, 2)
        invoke.assert_called_once_with(['docker', 'pull', tag])

    def test_host_pauses_new_artifact_before_dispatch_but_allows_reuse(self):
        from types import SimpleNamespace
        with tempfile.TemporaryDirectory() as temp:
            driver = self.driver(Path(temp))
            driver.receipt['projects']['hello'].update(head_sha='a'*40, tree_sha='b'*40)
            digest = 'registry:5000/local/hello@sha256:'+'c'*64
            built = {'built_commit': 'a'*40, 'tree_sha': 'b'*40, 'image': digest,
                     'wall_seconds': 0.2, 'reused': True}
            probe_new = SimpleNamespace(returncode=0, stdout='{"reused": false}')
            with patch.object(acceptance.subprocess, 'run', return_value=probe_new) as run, \
                 patch.object(acceptance.local_stack, 'artifact_admission', return_value={'admitted': False}):
                with self.assertRaisesRegex(ValueError, 'artifact admission threshold'):
                    driver.publish('hello', 'rust@sha256:'+'d'*64, 'debian@sha256:'+'e'*64)
            self.assertEqual(run.call_count, 1)
            probe_reused = SimpleNamespace(returncode=0, stdout='{"reused": true}')
            published = SimpleNamespace(returncode=0, stdout=json.dumps(built))
            with patch.object(acceptance.subprocess, 'run', side_effect=[probe_reused, published]) as run, \
                 patch.object(acceptance.local_stack, 'artifact_admission') as admission, \
                 patch.object(driver, 'request', return_value={'id': 'observation'}):
                driver.publish('hello', 'rust@sha256:'+'d'*64, 'debian@sha256:'+'e'*64)
            self.assertEqual(run.call_count, 2)
            admission.assert_not_called()

    def test_successful_worker_without_changed_commit_cannot_pass_acceptance(self):
        with tempfile.TemporaryDirectory() as temp:
            driver = self.driver(Path(temp))
            driver.receipt['stages'].append({'stage': 'seed', 'project_id': driver.project_id('hello'),
                                           'commit_sha': 'a'*40})
            with patch.object(driver, 'bridge', return_value={'status': 'succeeded',
                    'run': {'head_commit_sha': 'a'*40}}):
                with self.assertRaisesRegex(ValueError, 'without a changed'):
                    driver.wait('hello', 0)
            self.assertFalse(driver.receipt_path.exists())

    def test_runtime_identity_rejects_non_loopback_endpoint_before_network(self):
        with tempfile.TemporaryDirectory() as temp:
            driver = self.driver(Path(temp))
            with self.assertRaisesRegex(ValueError, 'loopback'):
                driver.verify_app('hello', 'https://example.com', 'commit', 'digest')

    def test_feedback_targets_exact_verified_preview_commit(self):
        with tempfile.TemporaryDirectory() as temp:
            driver = self.driver(Path(temp))
            reviewed = 'a' * 40
            run = {'run_id': 'run-1', 'head_commit_sha': reviewed, 'validated_sha': reviewed,
                   'preview': {'preview_id': 'preview-1', 'url': 'http://127.0.0.1:17430',
                               'commit_sha': reviewed, 'artifact_digest': 'image@sha256:'+'b'*64}}
            driver.receipt['projects']['hello']['artifact_digest'] = run['preview']['artifact_digest']
            with patch.object(driver, 'run', return_value=run), \
                 patch.object(driver, 'verify_app') as verify, \
                 patch.object(driver, 'bridge', return_value={'steps': [
                     {'name': 'implement', 'kind': 'agent', 'state': 'succeeded'}]}), \
                 patch.object(driver, 'request', side_effect=[{'feedback_id': 'feedback-1'}, {'id': 'observation'}]) as request:
                driver.feedback('hello', 0)
            verify.assert_called_once_with('hello', run['preview']['url'], reviewed,
                                           run['preview']['artifact_digest'])
            self.assertEqual(request.call_args_list[0].args[3]['target_commit_sha'], reviewed)
            self.assertEqual(driver.receipt['stages'][-1]['target_commit_sha'], reviewed)
            self.assertEqual(driver.receipt['feedback_baselines']['hello']['agent_steps'], ['implement'])

    def test_stale_preview_cannot_receive_feedback(self):
        with tempfile.TemporaryDirectory() as temp:
            driver = self.driver(Path(temp))
            driver.receipt['projects']['hello']['artifact_digest'] = 'image@sha256:'+'b'*64
            stale = {'run_id': 'run-1', 'head_commit_sha': 'a'*40, 'validated_sha': 'a'*40,
                     'preview': {'preview_id': 'preview-1', 'url': 'http://127.0.0.1:17430',
                                 'commit_sha': 'c'*40, 'artifact_digest': 'image@sha256:'+'b'*64,
                                 'stale': True}}
            with patch.object(driver, 'run', return_value=stale), \
                 patch.object(driver, 'verify_app') as verify, \
                 patch.object(driver, 'request') as request:
                with self.assertRaises(acceptance.AwaitingProgress):
                    driver.feedback('hello', 0)
            verify.assert_not_called()
            request.assert_not_called()

    def test_feedback_revision_requires_a_new_branch_commit(self):
        with tempfile.TemporaryDirectory() as temp:
            driver = self.driver(Path(temp))
            reviewed = 'a'*40
            driver.receipt['stages'].append({'stage': 'feedback', 'project_id': driver.project_id('hello'),
                                            'target_commit_sha': reviewed})
            with patch.object(driver, 'bridge', return_value={'status': 'succeeded',
                    'run': {'head_commit_sha': reviewed}}):
                with self.assertRaisesRegex(acceptance.AwaitingProgress, 'feedback revision has not committed'):
                    driver.wait('hello', 0)

    def test_feedback_revision_requires_a_new_completed_agent_step(self):
        with tempfile.TemporaryDirectory() as temp:
            driver = self.driver(Path(temp))
            old = 'a'*40
            driver.receipt['stages'].append({'stage': 'feedback', 'project_id': driver.project_id('hello'),
                                            'target_commit_sha': old})
            driver.receipt['feedback_baselines'] = {'hello': {'target_commit_sha': old,
                'agent_steps': ['implement', 'review']}}
            summary = {'status': 'succeeded', 'run': {'head_commit_sha': 'b'*40},
                       'steps': [{'name': 'implement', 'kind': 'agent', 'state': 'succeeded',
                                  'attempts': 1}]}
            with patch.object(driver, 'bridge', return_value=summary), \
                 patch.object(driver, 'request') as request:
                with self.assertRaisesRegex(acceptance.AwaitingProgress, 'no completed agent revision'):
                    driver.wait('hello', 0)
            request.assert_not_called()
            summary['steps'].append({'name': 'implement.followup-1', 'kind': 'agent',
                                     'state': 'succeeded', 'attempts': 1})
            with patch.object(driver, 'bridge', return_value=summary), \
                 patch.object(driver, 'request', return_value={'id': 'observation'}):
                driver.wait('hello', 0)
            self.assertEqual(driver.receipt['stages'][-1]['stage'], 'worker_completed')

    def test_native_feedback_wake_schedules_same_run_without_explicit_step(self):
        with tempfile.TemporaryDirectory() as temp:
            driver = self.driver(Path(temp))
            target = 'a'*40
            branch = 'refs/heads/horde/run-1'
            driver.receipt['projects']['hello']['branch_ref'] = branch
            driver.receipt['feedback_baselines'] = {'hello': {'target_commit_sha': target,
                'agent_steps': ['implement', 'review']}}
            run = {'run_id': 'run-1', 'branch_ref': branch, 'head_commit_sha': target,
                   'feedback': [{'feedback_id': 'test-round-hello-feedback',
                                 'target_commit_sha': target, 'delivery_state': 'delivered'}]}
            native = 'implement.followup-deadbeef'
            with patch.object(driver, 'run', return_value=run), \
                 patch.object(driver, 'bridge', return_value={'steps': [
                     {'name': native, 'state': 'pending'}], 'workers': []}) as bridge, \
                 patch.object(driver, 'request', return_value={'id': 'observation'}):
                driver.continue_feedback('hello', 0)
            self.assertNotIn('add_steps', [call.args[1] for call in bridge.call_args_list])
            self.assertEqual(driver.receipt['stages'][-1]['revision_step_id'], native)
            self.assertEqual(driver.receipt['stages'][-1]['revision_source'], 'horde_wake')

    def test_feedback_fallback_adds_one_exact_same_run_step_and_reconciles_replay(self):
        with tempfile.TemporaryDirectory() as temp:
            driver = self.driver(Path(temp))
            target = 'a'*40
            branch = 'refs/heads/horde/run-1'
            driver.receipt['projects']['hello']['branch_ref'] = branch
            driver.receipt['feedback_baselines'] = {'hello': {'target_commit_sha': target,
                'agent_steps': ['implement', 'review']}}
            run = {'run_id': 'run-1', 'branch_ref': branch, 'head_commit_sha': target,
                   'feedback': [{'feedback_id': 'test-round-hello-feedback',
                                 'target_commit_sha': target, 'delivery_state': 'delivered'}]}
            source = {'id': 'implement', 'kind': 'agent', 'role': 'worker',
                      'needs': ['plan'], 'scope': ['.'], 'tools': ['command'],
                      'instructions': 'Initial change', 'attempts': 3}
            steps = [{'name': 'implement', 'kind': 'agent', 'state': 'succeeded',
                      'spec': json.dumps(source)}]
            def bridge(project, operation, payload):
                self.assertEqual(project, 'hello')
                if operation == 'inspect': return {'steps': steps, 'workers': []}
                if operation == 'summary': return {'status': 'succeeded',
                    'run': {'branch_ref': branch, 'head_commit_sha': target},
                    'steps': [{'name': 'review', 'state': 'succeeded'}]}
                self.assertEqual(operation, 'add_steps')
                spec = payload['steps'][0]
                steps.append({'name': spec['id'], 'spec': json.dumps(spec),
                              'kind': 'agent', 'state': 'pending'})
                return {'revision': 2}
            with patch.object(driver, 'run', return_value=run), \
                 patch.object(driver, 'bridge', side_effect=bridge) as calls, \
                 patch.object(driver, 'request', return_value={'id': 'observation'}):
                driver.continue_feedback('hello', 0)
                driver.continue_feedback('hello', 0)
            added = [call.args[2]['steps'][0] for call in calls.call_args_list
                     if call.args[1] == 'add_steps']
            self.assertEqual(len(added), 1)
            self.assertEqual(added[0]['needs'], ['review'])
            self.assertEqual(added[0]['scope'], ['.'])
            self.assertIn(target, added[0]['instructions'])
            self.assertEqual(driver.receipt['projects']['hello']['run_id'], 'run-1')

    def test_feedback_fallback_reconciles_lost_add_steps_response(self):
        with tempfile.TemporaryDirectory() as temp:
            driver = self.driver(Path(temp))
            target = 'a'*40
            branch = 'refs/heads/horde/run-1'
            driver.receipt['projects']['hello']['branch_ref'] = branch
            driver.receipt['feedback_baselines'] = {'hello': {'target_commit_sha': target,
                'agent_steps': ['implement', 'review']}}
            run = {'run_id': 'run-1', 'branch_ref': branch, 'head_commit_sha': target,
                   'feedback': [{'feedback_id': 'test-round-hello-feedback',
                                 'target_commit_sha': target, 'delivery_state': 'delivered'}]}
            source = {'id': 'implement', 'kind': 'agent', 'role': 'worker',
                      'scope': ['.'], 'tools': ['command'], 'instructions': 'Initial'}
            steps = [{'name': 'implement', 'spec': source, 'kind': 'agent'}]
            def bridge(project, operation, payload):
                if operation == 'inspect': return {'steps': steps, 'workers': []}
                if operation == 'summary': return {'status': 'succeeded',
                    'run': {'branch_ref': branch, 'head_commit_sha': target},
                    'steps': [{'name': 'review', 'state': 'succeeded'}]}
                spec = payload['steps'][0]
                steps.append({'name': spec['id'], 'spec': spec, 'kind': 'agent'})
                raise OSError('lost response')
            with patch.object(driver, 'run', return_value=run), \
                 patch.object(driver, 'bridge', side_effect=bridge), \
                 patch.object(driver, 'request', return_value={'id': 'observation'}):
                driver.continue_feedback('hello', 0)
            self.assertRegex(driver.receipt['stages'][-1]['revision_step_id'], r'^feedback_[0-9a-f]{32}$')

    def test_notified_worker_holds_fallback_until_native_wake_resolves(self):
        with tempfile.TemporaryDirectory() as temp:
            driver = self.driver(Path(temp))
            target = 'a'*40
            driver.receipt['projects']['hello']['branch_ref'] = 'refs/heads/horde/run-1'
            driver.receipt['feedback_baselines'] = {'hello': {'target_commit_sha': target,
                'agent_steps': ['implement', 'review']}}
            run = {'run_id': 'run-1', 'branch_ref': 'refs/heads/horde/run-1',
                   'head_commit_sha': target, 'feedback': [{'feedback_id': 'test-round-hello-feedback',
                       'target_commit_sha': target, 'delivery_state': 'delivered'}]}
            with patch.object(driver, 'run', return_value=run), \
                 patch.object(driver, 'bridge', return_value={'steps': [],
                     'workers': [{'status': 'notified'}]}) as bridge:
                with self.assertRaises(acceptance.AwaitingProgress):
                    driver.continue_feedback('hello', 0)
            self.assertNotIn('add_steps', [call.args[1] for call in bridge.call_args_list])

    def test_recovery_accepts_blocked_task_with_failed_agent_step_and_exact_run_branch(self):
        with tempfile.TemporaryDirectory() as temp:
            driver = self.driver(Path(temp))
            branch = 'refs/heads/horde/run-1'
            driver.receipt['projects']['hello']['branch_ref'] = branch
            old_head, worker_head, new_head = 'a'*40, 'b'*40, 'd'*40
            failed = {'status': 'blocked', 'run': {'run_id': 'run-1', 'branch_ref': branch,
                     'head_sha': old_head}, 'steps': [{'name': 'implement', 'kind': 'agent', 'state': 'failed'}]}
            key = str(uuid.uuid5(uuid.NAMESPACE_URL,
                f'https://horde.sh/installations/local/runs/run-1/recover/implement/{old_head}/{old_head}'))
            recovered = {'recovered': True, 'worker_commit_sha': worker_head,
                         'run_head_sha': new_head, 'tree_sha': 'c'*40, 'branch_ref': branch,
                         'idempotency_key': key}
            with patch.object(driver, 'bridge', side_effect=[failed, recovered]) as bridge, \
                 patch.object(driver, 'failed_worker_head', return_value=old_head), \
                 patch.object(driver, 'integrated_tree', return_value='c'*40) as tree, \
                 patch.object(driver, 'request', return_value={'id': 'observation'}):
                driver.recover('hello')
            self.assertEqual([call.args[1] for call in bridge.call_args_list],
                             ['summary', 'run_recover_step'])
            payload = bridge.call_args_list[1].args[2]
            self.assertEqual(payload['step'], 'implement')
            self.assertEqual(payload['expected_worker_head'], old_head)
            self.assertEqual(payload['expected_run_head'], old_head)
            self.assertEqual(payload['validation'], ['cargo', 'test', '--locked'])
            self.assertEqual(payload['idempotency_key'], key)
            tree.assert_called_once_with('hello', 'run-1', new_head)
            self.assertEqual(driver.receipt['stages'][-1]['worker_commit_sha'], worker_head)
            self.assertEqual(driver.receipt['stages'][-1]['run_head_sha'], new_head)
            self.assertNotIn('private', driver.receipt_path.read_text())

    def test_recovery_rejects_tree_mismatch_after_distinct_merge_commit(self):
        with tempfile.TemporaryDirectory() as temp:
            driver = self.driver(Path(temp))
            old_head = 'a'*40
            failed = {'status': 'failed', 'run': {'run_id': 'run-1',
                'branch_ref': 'refs/heads/horde/run-1', 'head_sha': old_head},
                'steps': [{'name': 'implement', 'kind': 'agent', 'state': 'failed'}]}
            key = str(uuid.uuid5(uuid.NAMESPACE_URL,
                f'https://horde.sh/installations/local/runs/run-1/recover/implement/{old_head}/{old_head}'))
            recovered = {'recovered': True, 'worker_commit_sha': 'b'*40,
                'run_head_sha': 'd'*40, 'tree_sha': 'c'*40,
                'branch_ref': 'refs/heads/horde/run-1', 'idempotency_key': key}
            with patch.object(driver, 'bridge', side_effect=[failed, recovered]), \
                 patch.object(driver, 'failed_worker_head', return_value=old_head), \
                 patch.object(driver, 'integrated_tree', return_value='e'*40), \
                 patch.object(driver, 'request') as request:
                with self.assertRaisesRegex(ValueError, 'tree differs'):
                    driver.recover('hello')
            request.assert_not_called()

    def test_recovery_holds_if_failed_step_or_run_identity_differs(self):
        with tempfile.TemporaryDirectory() as temp:
            driver = self.driver(Path(temp))
            summary = {'status': 'running', 'run': {'run_id': 'run-1', 'head_sha': 'a'*40},
                       'steps': [{'name': 'implement', 'kind': 'agent', 'state': 'failed'}]}
            with patch.object(driver, 'bridge', return_value=summary) as bridge:
                with self.assertRaisesRegex(ValueError, 'failed agent step'):
                    driver.recover('hello')
            self.assertEqual(bridge.call_count, 1)
            summary['status'] = 'failed'
            summary['run']['run_id'] = 'another-run'
            with patch.object(driver, 'bridge', return_value=summary) as bridge:
                with self.assertRaisesRegex(ValueError, 'identity changed'):
                    driver.recover('hello')
            self.assertEqual(bridge.call_count, 1)

    def test_recovery_replays_persisted_request_after_lost_response(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            driver = self.driver(root)
            old_head, worker_head, merged = 'a'*40, 'b'*40, 'd'*40
            branch = 'refs/heads/horde/run-1'
            driver.receipt['projects']['hello']['branch_ref'] = branch
            failed = {'status': 'failed', 'run': {'run_id': 'run-1', 'branch_ref': branch,
                'head_sha': old_head}, 'steps': [{'name': 'implement', 'kind': 'agent', 'state': 'failed'}]}
            with patch.object(driver, 'bridge', side_effect=[failed, ValueError('lost response')]), \
                 patch.object(driver, 'failed_worker_head', return_value=worker_head):
                with self.assertRaisesRegex(ValueError, 'lost response'):
                    driver.recover('hello')
            saved = json.loads(driver.receipt_path.read_text())['recovery_requests']['hello']
            self.assertEqual(saved['request']['expected_worker_head'], worker_head)
            self.assertEqual(saved['request']['expected_run_head'], old_head)
            retry = acceptance.Acceptance(root, 'test-round')
            retry.project_id = driver.project_id
            replay = {'recovered': True, 'worker_commit_sha': 'c'*40,
                'run_head_sha': merged, 'tree_sha': 'e'*40, 'branch_ref': branch,
                'idempotency_key': saved['request']['idempotency_key']}
            with patch.object(retry, 'bridge', return_value=replay) as bridge, \
                 patch.object(retry, 'failed_worker_head') as inspect, \
                 patch.object(retry, 'integrated_tree', return_value='e'*40), \
                 patch.object(retry, 'request', return_value={'id': 'observation'}):
                retry.recover('hello')
            inspect.assert_not_called()
            bridge.assert_called_once_with('hello', 'run_recover_step', saved['request'])
            self.assertEqual(retry.receipt['stages'][-1]['run_head_sha'], merged)

    def test_two_failed_agent_steps_get_distinct_recovery_requests(self):
        with tempfile.TemporaryDirectory() as temp:
            driver = self.driver(Path(temp))
            branch = 'refs/heads/horde/run-1'
            driver.receipt['projects']['hello']['branch_ref'] = branch
            def summary(step, head):
                return {'status': 'failed', 'run': {'run_id': 'run-1',
                    'branch_ref': branch, 'head_sha': head},
                    'steps': [{'name': step, 'kind': 'agent', 'state': 'failed'}]}
            def recovered(worker_commit, run_head, tree, key):
                return {'recovered': True, 'worker_commit_sha': worker_commit,
                    'run_head_sha': run_head, 'tree_sha': tree,
                    'branch_ref': branch, 'idempotency_key': key}
            first_key = str(uuid.uuid5(uuid.NAMESPACE_URL,
                'https://horde.sh/installations/local/runs/run-1/recover/implement/'+('a'*40)+'/'+('a'*40)))
            followup = 'implement.followup-1'
            second_key = str(uuid.uuid5(uuid.NAMESPACE_URL,
                'https://horde.sh/installations/local/runs/run-1/recover/'+followup+'/'+('d'*40)+'/'+('d'*40)))
            replies = [summary('implement', 'a'*40), recovered('b'*40, 'd'*40, 'c'*40, first_key),
                       summary(followup, 'd'*40), recovered('e'*40, 'f'*40, '1'*40, second_key)]
            with patch.object(driver, 'bridge', side_effect=replies) as bridge, \
                 patch.object(driver, 'failed_worker_head', side_effect=['a'*40, 'd'*40]), \
                 patch.object(driver, 'integrated_tree', side_effect=['c'*40, '1'*40]), \
                 patch.object(driver, 'request', return_value={'id': 'observation'}):
                driver.recover('hello')
                self.assertNotIn('hello', driver.receipt['recovery_requests'])
                driver.recover('hello')
            self.assertNotIn('hello', driver.receipt['recovery_requests'])
            self.assertEqual([bridge.call_args_list[i].args[2]['step'] for i in (1, 3)],
                             ['implement', followup])
            self.assertNotEqual(first_key, second_key)
            self.assertEqual([stage['run_head_sha'] for stage in driver.receipt['stages']],
                             ['d'*40, 'f'*40])

    def test_completed_recovery_clears_stale_pending_request_after_crash(self):
        with tempfile.TemporaryDirectory() as temp:
            driver = self.driver(Path(temp))
            request = {'step': 'implement', 'expected_worker_head': 'a'*40,
                       'expected_run_head': 'a'*40, 'validation': ['cargo', 'test', '--locked'],
                       'idempotency_key': 'recover-once'}
            driver.receipt['recovery_requests'] = {'hello': {'run_id': 'run-1',
                'branch_ref': 'refs/heads/horde/run-1', 'request': request}}
            driver.receipt['stages'].append({'stage': 'agent_work_recovered',
                'project_id': driver.project_id('hello'), 'idempotency_key': 'recover-once',
                'run_head_sha': 'b'*40, 'signals_observation_id': 'observed'})
            with patch.object(driver, 'bridge', return_value={'status': 'running'}) as bridge:
                result = driver.recover('hello')
            bridge.assert_called_once_with('hello', 'summary', {})
            self.assertEqual(result['run_head_sha'], 'b'*40)
            self.assertNotIn('hello', driver.receipt['recovery_requests'])

    def test_failed_worker_head_uses_latest_scoped_worker_not_run_head(self):
        with tempfile.TemporaryDirectory() as temp:
            driver = self.driver(Path(temp))
            project_id = driver.project_id('hello')
            worker_id, step_id = '33323550-5470-42a6-87c4-5ad0f1d4e7d1', 'step-1'
            workspace = f'/workspace/.horde-workspaces/{project_id}/run-1/{worker_id}'
            inspection = {'steps': [{'id': step_id, 'name': 'implement', 'state': 'failed'}],
                'attempts': [{'step': step_id, 'worker': worker_id, 'state': 'failed'}],
                'workers': [{'id': worker_id, 'step': step_id, 'status': 'failed',
                             'workspace': workspace}]}
            from types import SimpleNamespace
            with patch.object(driver, 'bridge', return_value=inspection), \
                 patch.object(acceptance.subprocess, 'run', return_value=SimpleNamespace(
                     returncode=0, stdout='b'*40+'\n')) as command:
                self.assertEqual(driver.failed_worker_head('hello', 'run-1', 'implement'), 'b'*40)
            self.assertIn(workspace, command.call_args.args[0])

    def test_release_rejects_changed_merge_tree_without_verified_receipt(self):
        with tempfile.TemporaryDirectory() as temp:
            driver = self.driver(Path(temp))
            built = 'a'*40
            digest = 'registry:5000/local/hello@sha256:'+'b'*64
            driver.receipt['projects']['hello'].update(tree_sha='c'*40,
                expected_main_head='d'*40, artifact_digest=digest)
            run = {'run_id': 'run-1', 'head_commit_sha': built, 'validated_sha': built,
                   'validation_id': 'validation-1'}
            preview = {'preview_id': 'preview-1', 'url': 'http://127.0.0.1:17430',
                       'commit_sha': built, 'artifact_digest': digest}
            release = {'state': 'succeeded', 'commit_sha': built, 'validated_tree_sha': 'e'*40,
                       'merge_commit_sha': 'f'*40, 'artifact_digest': digest}
            with patch.object(driver, 'ready_preview', return_value=(run, preview)), \
                 patch.object(driver, 'verify_app'), \
                 patch.object(driver, 'request', side_effect=[{'acceptance_id': 'accept-1'}, release]) as request:
                with self.assertRaisesRegex(ValueError, 'merge tree differs'):
                    driver.release('hello', 0)
            self.assertEqual(request.call_count, 2)
            self.assertFalse(driver.receipt_path.exists())


if __name__ == '__main__':
    unittest.main()
