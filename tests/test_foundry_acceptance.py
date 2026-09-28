import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch
from types import SimpleNamespace

sys.path.insert(0, str(Path(__file__).parents[1] / 'scripts'))
import foundry_acceptance as foundry


COMMIT = 'a' * 40
TREE = 'b' * 40
MAIN = 'c' * 40
IMAGE = 'registry:5000/foundry/system@sha256:' + 'd' * 64


class FoundryAcceptanceTest(unittest.TestCase):
    def driver(self, root):
        (root / 'credentials.json').write_text(json.dumps({
            'scope': 'foundry', 'human': 'secret-human', 'signals': 'secret-signals',
            'bridge': {'system': 'secret-bridge'}}))
        return foundry.Acceptance(root, 'signals-round-1')

    def test_receipt_records_only_safe_identity_and_not_model_or_tokens(self):
        with tempfile.TemporaryDirectory() as temporary:
            driver = self.driver(Path(temporary))
            with patch.object(driver, 'request', return_value={'id': 'observation-1'}):
                driver.record('requested', 0, {'run_id': 'run-1', 'model_text': 'private response',
                         'signature_hex': 'signed-secret', 'token': 'secret-human'})
            receipt = driver.receipt_path.read_text()
            self.assertIn('run-1', receipt)
            self.assertNotIn('private response', receipt)
            self.assertNotIn('signed-secret', receipt)
            self.assertNotIn('secret-human', receipt)
            self.assertFalse(driver.receipt['end_to_end_verified'])

    def test_agent_start_requires_explicit_local_quiescence_gate(self):
        with tempfile.TemporaryDirectory() as temporary:
            driver = self.driver(Path(temporary))
            with patch.object(driver, 'request') as request:
                with self.assertRaisesRegex(ValueError, 'Local Hello'):
                    driver.agent(0, allow_model=False)
            request.assert_not_called()

    def test_foundry_submission_is_system_scoped_and_agent_driven(self):
        with tempfile.TemporaryDirectory() as temporary:
            driver = self.driver(Path(temporary))
            payload = driver.submission()
            self.assertEqual(payload['tenant_id'], 'foundry')
            self.assertEqual(payload['project_id'], 'cf138992-6bec-59f7-bbe8-8218a9ed3312')
            self.assertIn('health', payload['objective'])
            self.assertIn('docker build --target checks .', payload['objective'])
            self.assertNotIn('Run go test ./...', payload['objective'])
            self.assertNotIn('project_id', driver.receipt['identity'])

    def test_checkpoint_requires_integrated_tree_and_component_receipt(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary); driver = self.driver(root)
            driver.receipt['identity'].update(run_id='run-1', head_sha=COMMIT,
                 tree_sha=TREE, expected_main_head=MAIN)
            build = root / 'build.json'
            build.write_text(json.dumps({'schema_version': 1, 'scope': 'foundry',
                'project_id': driver.project_id, 'project_slug': 'system',
                'component': 'discover', 'run_id': 'run-1', 'built_commit': COMMIT,
                'tree_sha': TREE, 'platform': 'linux/arm64', 'image': IMAGE}))
            with patch.object(driver, 'bridge') as bridge:
                with self.assertRaisesRegex(ValueError, 'component'):
                    driver.checkpoint(build)
            bridge.assert_not_called()

    def test_valid_checkpoint_binds_exact_artifact_and_docker_checks(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary); driver = self.driver(root)
            driver.receipt['identity'].update(run_id='run-1', head_sha=COMMIT,
                 tree_sha=TREE, expected_main_head=MAIN)
            build = root / 'build.json'
            build.write_text(json.dumps({'schema_version': 1, 'scope': 'foundry',
                'project_id': driver.project_id, 'project_slug': 'system',
                'component': 'signals', 'run_id': 'run-1', 'built_commit': COMMIT,
                'tree_sha': TREE, 'platform': 'linux/arm64', 'image': IMAGE}))
            with patch.object(driver, 'bridge', return_value={'validation_id': 'validation-1'}) as bridge, \
                 patch.object(driver, 'request', return_value={'id': 'observation'}):
                driver.checkpoint(build)
            self.assertEqual([call.args[0] for call in bridge.call_args_list],
                             ['run_checkpoint', 'run_publish'])
            signed = bridge.call_args_list[0].args[1]
            self.assertEqual(signed['artifact_digest'], IMAGE)
            self.assertEqual(signed['validation'], ['docker', 'build', '--target', 'checks', '.'])
            self.assertNotIn('secret-', driver.receipt_path.read_text())

    def test_pinned_go_and_distroless_images_come_from_committed_recipe(self):
        with tempfile.TemporaryDirectory() as temporary:
            recipe = Path(temporary) / 'Dockerfile'
            recipe.write_text('FROM golang@sha256:' + 'a'*64 + ' AS source\n'
                              'FROM gcr.io/distroless/static-debian12@sha256:' + 'b'*64 + '\n')
            self.assertEqual(foundry.pinned_images(recipe),
                ('golang@sha256:' + 'a'*64, 'gcr.io/distroless/static-debian12@sha256:' + 'b'*64))
            recipe.write_text('FROM golang:latest AS source\nFROM scratch\n')
            with self.assertRaisesRegex(ValueError, 'pinned'):
                foundry.pinned_images(recipe)

    def test_new_foundry_artifact_requires_scoped_admission_but_reuse_does_not(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary); driver = self.driver(root)
            repo = root / 'repositories/system'; repo.mkdir(parents=True)
            (repo / 'Dockerfile').write_text('FROM golang@sha256:'+'a'*64+' AS source\n'
                  'FROM gcr.io/distroless/static-debian12@sha256:'+'b'*64+'\n')
            driver.receipt['identity'].update(run_id='run-1', head_sha=COMMIT, tree_sha=TREE)
            build = {'schema_version': 1, 'scope': 'foundry', 'project_id': driver.project_id,
                     'project_slug': 'system', 'component': 'signals', 'run_id': 'run-1',
                     'built_commit': COMMIT, 'tree_sha': TREE, 'platform': 'linux/arm64',
                     'image': IMAGE}
            for reused in (False, True):
                with patch.object(foundry.local_stack, 'compose_command', return_value=['compose']), \
                     patch.object(foundry.local_stack, 'artifact_admission', return_value={'admitted': True}) as admission, \
                     patch.object(foundry.subprocess, 'run', side_effect=[
                         SimpleNamespace(returncode=0, stdout=json.dumps({'reused': reused})),
                         SimpleNamespace(returncode=0, stdout=json.dumps(build))]) as run, \
                     patch.object(driver, 'request', return_value={'id': 'observation'}):
                    driver.publish()
                self.assertEqual(admission.call_count, 0 if reused else 1)
                sent = json.loads(run.call_args_list[1].kwargs['input'])
                self.assertEqual('registry_admission' in sent, not reused)
                self.assertEqual(sent['component'], 'signals')

    def test_feedback_revision_requires_new_commit_on_same_run_branch(self):
        with tempfile.TemporaryDirectory() as temporary:
            driver = self.driver(Path(temporary))
            driver.receipt['identity'].update(run_id='run-1', branch_ref='refs/heads/horde/run-1')
            driver.receipt['stages'].append({'stage': 'feedback', 'target_commit_sha': COMMIT})
            driver.receipt['feedback_prior_steps'] = []
            with patch.object(driver, 'bridge', return_value={'status': 'succeeded',
                 'run': {'head_commit_sha': COMMIT, 'branch_ref': 'refs/heads/horde/run-1'}}):
                with self.assertRaises(foundry.AwaitingProgress):
                    driver.wait(0)

    def test_delivered_feedback_appends_one_same_run_agent_step_and_replays(self):
        with tempfile.TemporaryDirectory() as temporary:
            driver = self.driver(Path(temporary))
            driver.receipt['identity'].update(run_id='run-1', branch_ref='refs/heads/horde/run-1')
            driver.receipt['stages'].append({'stage': 'feedback', 'target_commit_sha': COMMIT})
            driver.receipt['feedback_prior_steps'] = []
            run = {'run_id': 'run-1', 'branch_ref': 'refs/heads/horde/run-1',
                   'head_commit_sha': COMMIT, 'feedback': [{
                     'feedback_id': 'signals-round-1-system-feedback',
                     'target_commit_sha': COMMIT, 'delivery_state': 'delivered'}]}
            steps = []
            def bridge(operation, payload=None):
                if operation == 'summary':
                    return {'status': 'succeeded', 'run': {'branch_ref': run['branch_ref'],
                                                          'head_commit_sha': COMMIT},
                            'steps': [{'name': 'review', 'state': 'succeeded'}]}
                if operation == 'inspect':
                    return {'steps': steps}
                self.assertEqual(operation, 'add_steps')
                steps.append({'name': payload['steps'][0]['id'],
                              'spec': json.dumps(payload['steps'][0]), 'state': 'pending'})
                return {'revision': 2}
            with patch.object(driver, 'run', return_value=run), \
                 patch.object(driver, 'bridge', side_effect=bridge) as call, \
                 patch.object(driver, 'request', return_value={'id': 'observation'}):
                driver.continue_feedback()
                driver.continue_feedback()
            added = [x.args[1] for x in call.call_args_list if x.args[0] == 'add_steps']
            self.assertEqual(len(added), 1)
            step = added[0]['steps'][0]
            self.assertEqual(step['kind'], 'agent')
            self.assertEqual(step['role'], 'worker')
            self.assertEqual(step['scope'], ['internal/signals/server.go',
                                              'internal/signals/server_test.go'])
            self.assertIn('docker build --target checks .', step['instructions'])
            self.assertEqual(driver.receipt['identity']['run_id'], 'run-1')

    def test_feedback_revision_holds_if_feedback_is_stale_or_undelivered(self):
        with tempfile.TemporaryDirectory() as temporary:
            driver = self.driver(Path(temporary))
            driver.receipt['identity'].update(run_id='run-1', branch_ref='refs/heads/horde/run-1')
            driver.receipt['stages'].append({'stage': 'feedback', 'target_commit_sha': COMMIT})
            driver.receipt['feedback_prior_steps'] = []
            run = {'run_id': 'run-1', 'branch_ref': 'refs/heads/horde/run-1',
                   'head_commit_sha': 'e'*40, 'feedback': [{
                     'feedback_id': 'signals-round-1-system-feedback',
                     'target_commit_sha': COMMIT, 'delivery_state': 'pending'}]}
            with patch.object(driver, 'run', return_value=run), \
                 patch.object(driver, 'bridge') as bridge:
                with self.assertRaisesRegex(ValueError, 'feedback'):
                    driver.continue_feedback()
            bridge.assert_not_called()

    def test_feedback_revision_recovers_lost_add_steps_response_by_readback(self):
        with tempfile.TemporaryDirectory() as temporary:
            driver = self.driver(Path(temporary))
            driver.receipt['identity'].update(run_id='run-1', branch_ref='refs/heads/horde/run-1')
            driver.receipt['stages'].append({'stage': 'feedback', 'target_commit_sha': COMMIT})
            driver.receipt['feedback_prior_steps'] = []
            run = {'run_id': 'run-1', 'branch_ref': 'refs/heads/horde/run-1',
                   'head_commit_sha': COMMIT, 'feedback': [{
                       'feedback_id': 'signals-round-1-system-feedback',
                       'target_commit_sha': COMMIT, 'delivery_state': 'delivered'}]}
            recorded = []
            def bridge(operation, payload=None):
                if operation == 'inspect': return {'steps': recorded}
                if operation == 'summary': return {'status': 'succeeded',
                    'run': {'branch_ref': run['branch_ref'], 'head_commit_sha': COMMIT},
                    'steps': [{'name': 'review', 'state': 'succeeded'}]}
                self.assertEqual(operation, 'add_steps')
                spec = payload['steps'][0]
                recorded.append({'name': spec['id'], 'spec': json.dumps(spec), 'state': 'pending'})
                raise OSError('lost response')
            with patch.object(driver, 'run', return_value=run), \
                 patch.object(driver, 'bridge', side_effect=bridge), \
                 patch.object(driver, 'request', return_value={'id': 'observation'}):
                result = driver.continue_feedback()
            self.assertRegex(result['revision_step_id'], r'^feedback-[0-9a-f]{20}$')
            self.assertEqual(len(recorded), 1)

    def test_notified_original_worker_uses_native_followup_without_extra_step(self):
        with tempfile.TemporaryDirectory() as temporary:
            driver = self.driver(Path(temporary))
            driver.receipt['identity'].update(run_id='run-1', branch_ref='refs/heads/horde/run-1')
            driver.receipt['stages'].append({'stage': 'feedback', 'target_commit_sha': COMMIT})
            driver.receipt['feedback_prior_steps'] = []
            run = {'run_id': 'run-1', 'branch_ref': 'refs/heads/horde/run-1',
                   'head_commit_sha': COMMIT, 'feedback': [{
                     'feedback_id': 'signals-round-1-system-feedback',
                     'target_commit_sha': COMMIT, 'delivery_state': 'delivered'}]}
            native = 'implement.followup-deadbeef'
            with patch.object(driver, 'run', return_value=run), \
                 patch.object(driver, 'bridge', return_value={'steps': [
                     {'name': native, 'state': 'running'}], 'workers': []}) as bridge, \
                 patch.object(driver, 'request', return_value={'id': 'observation'}):
                result = driver.continue_feedback(wait_seconds=0)
            self.assertEqual(result['revision_step_id'], native)
            self.assertNotIn('add_steps', [call.args[0] for call in bridge.call_args_list])

    def test_notified_worker_holds_explicit_revision_until_native_wake_resolves(self):
        with tempfile.TemporaryDirectory() as temporary:
            driver = self.driver(Path(temporary))
            driver.receipt['identity'].update(run_id='run-1', branch_ref='refs/heads/horde/run-1')
            driver.receipt['stages'].append({'stage': 'feedback', 'target_commit_sha': COMMIT})
            driver.receipt['feedback_prior_steps'] = []
            run = {'run_id': 'run-1', 'branch_ref': 'refs/heads/horde/run-1',
                   'head_commit_sha': COMMIT, 'feedback': [{
                     'feedback_id': 'signals-round-1-system-feedback',
                     'target_commit_sha': COMMIT, 'delivery_state': 'delivered'}]}
            with patch.object(driver, 'run', return_value=run), \
                 patch.object(driver, 'bridge', return_value={'steps': [],
                     'workers': [{'status': 'notified'}]}) as bridge:
                with self.assertRaises(foundry.AwaitingProgress):
                    driver.continue_feedback(wait_seconds=0)
            self.assertNotIn('add_steps', [call.args[0] for call in bridge.call_args_list])

    def test_planner_followup_from_broadcast_holds_revision(self):
        with tempfile.TemporaryDirectory() as temporary:
            driver = self.driver(Path(temporary))
            driver.receipt['identity'].update(run_id='run-1', branch_ref='refs/heads/horde/run-1')
            driver.receipt['stages'].append({'stage': 'feedback', 'target_commit_sha': COMMIT})
            driver.receipt['feedback_prior_steps'] = ['plan', 'implement', 'review']
            run = {'run_id': 'run-1', 'branch_ref': 'refs/heads/horde/run-1',
                   'head_commit_sha': COMMIT, 'feedback': [{
                     'feedback_id': 'signals-round-1-system-feedback',
                     'target_commit_sha': COMMIT, 'delivery_state': 'delivered'}]}
            with patch.object(driver, 'run', return_value=run), \
                 patch.object(driver, 'bridge', return_value={'steps': [
                     {'name': 'plan.followup-deadbeef', 'state': 'running'}], 'workers': []}) as bridge:
                with self.assertRaisesRegex(ValueError, 'unrelated native followup'):
                    driver.continue_feedback(wait_seconds=0)
            self.assertNotIn('add_steps', [call.args[0] for call in bridge.call_args_list])

    def test_recover_binds_failed_attempt_worker_and_run_heads_then_replays(self):
        with tempfile.TemporaryDirectory() as temporary:
            driver = self.driver(Path(temporary))
            driver.receipt['identity'].update(run_id='run-1', branch_ref='refs/heads/horde/run-1')
            worker_head = 'e'*40
            expected_run = COMMIT
            recovered = 'f'*40
            tree = '9'*40
            inspect = {'task': {'status': 'failed'},
                       'steps': [{'id': 'step-1', 'name': 'implement', 'state': 'failed'}],
                       'attempts': [{'id': 'attempt-z', 'step': 'step-1',
                                     'worker': 'worker-z', 'state': 'failed', 'started': 100},
                                    {'id': 'attempt-1', 'step': 'step-1',
                                     'worker': 'worker-1', 'state': 'failed', 'started': 100}],
                       'workers': [{'id': 'worker-z', 'workspace':
                           '/workspace/.horde-workspaces/'+driver.project_id+'/run-1/worker-z'},
                           {'id': 'worker-1', 'workspace':
                           '/workspace/.horde-workspaces/'+driver.project_id+'/run-1/worker-1'}]}
            summary = {'status': 'failed', 'run': {'head_commit_sha': expected_run,
                                                  'branch_ref': 'refs/heads/horde/run-1'}}
            response = {'recovered': True, 'task': 'run-1', 'step': 'implement',
                        'worker_commit_sha': '8'*40, 'run_head_sha': recovered,
                        'tree_sha': tree, 'branch_ref': 'refs/heads/horde/run-1',
                        'validation': ['docker', 'build', '--target', 'checks', '.'],
                        'idempotency_key': 'signals-round-1-system-recover-implement-attempt-1'}
            def bridge(operation, payload=None):
                return {'inspect': inspect, 'summary': summary}.get(operation, response)
            with patch.object(driver, 'bridge', side_effect=bridge) as call, \
                 patch.object(driver, 'worker_head', return_value=worker_head), \
                 patch.object(driver, 'integrated_tree', return_value=tree) as tree_read, \
                 patch.object(driver, 'request', return_value={'id': 'observation'}):
                actual = driver.recover()
            self.assertEqual(actual, response)
            tree_read.assert_called_once_with('run-1', recovered)
            requests = [x.args[1] for x in call.call_args_list if x.args[0] == 'run_recover_step']
            self.assertEqual(len(requests), 2)
            self.assertEqual(requests[0], requests[1])
            self.assertEqual(requests[0]['expected_worker_head'], worker_head)
            self.assertEqual(requests[0]['expected_run_head'], expected_run)
            self.assertEqual(requests[0]['validation'], ['docker', 'build', '--target', 'checks', '.'])
            self.assertEqual(driver.receipt['identity']['head_sha'], recovered)
            self.assertNotIn('recovery_request', driver.receipt)

    def test_recover_failed_native_revision_amid_unrelated_followups(self):
        with tempfile.TemporaryDirectory() as temporary:
            driver = self.driver(Path(temporary))
            driver.receipt['identity'].update(run_id='run-1', branch_ref='refs/heads/horde/run-1')
            driver.receipt['stages'].append({'stage': 'feedback', 'target_commit_sha': COMMIT})
            driver.receipt['feedback_prior_steps'] = ['plan', 'implement', 'review']
            revision = 'implement.followup-deadbeef'
            inspect = {'task': {'status': 'blocked'},
                       'steps': [{'id': 'original', 'name': 'implement', 'state': 'succeeded'},
                                 {'id': 'revision', 'name': revision, 'state': 'failed'},
                                 {'id': 'planner', 'name': 'plan.followup-cafebabe', 'state': 'succeeded'},
                                 {'id': 'reviewer', 'name': 'review.followup-cafebabe', 'state': 'pending'}],
                       'attempts': [{'id': 'attempt-1', 'step': 'revision',
                                     'worker': 'worker-1', 'state': 'failed'}],
                       'workers': [{'id': 'worker-1', 'workspace':
                           '/workspace/.horde-workspaces/'+driver.project_id+'/run-1/worker-1'}]}
            summary = {'status': 'blocked', 'run': {'head_commit_sha': COMMIT,
                                                  'branch_ref': 'refs/heads/horde/run-1'}}
            run = {'run_id': 'run-1', 'branch_ref': 'refs/heads/horde/run-1',
                   'feedback': [{'feedback_id': 'signals-round-1-system-feedback',
                                 'target_commit_sha': COMMIT, 'delivery_state': 'delivered'}]}
            response = {'recovered': True, 'task': 'run-1', 'step': revision,
                        'worker_commit_sha': '8'*40, 'run_head_sha': 'f'*40,
                        'tree_sha': '9'*40, 'branch_ref': 'refs/heads/horde/run-1',
                        'validation': ['docker', 'build', '--target', 'checks', '.'],
                        'idempotency_key': 'signals-round-1-system-recover-'+revision+'-attempt-1'}
            def bridge(operation, payload=None):
                return {'inspect': inspect, 'summary': summary}.get(operation, response)
            with patch.object(driver, 'bridge', side_effect=bridge) as call, \
                 patch.object(driver, 'run', return_value=run), \
                 patch.object(driver, 'worker_head', return_value='e'*40), \
                 patch.object(driver, 'integrated_tree', return_value='9'*40), \
                 patch.object(driver, 'request', return_value={'id': 'observation'}):
                driver.recover()
            requests = [x.args[1] for x in call.call_args_list if x.args[0] == 'run_recover_step']
            self.assertEqual(len(requests), 2)
            self.assertEqual(requests[0]['step'], revision)
            self.assertEqual(driver.receipt['identity']['revision_step_id'], revision)

    def test_recover_native_revision_holds_with_active_attempt(self):
        with tempfile.TemporaryDirectory() as temporary:
            driver = self.driver(Path(temporary))
            driver.receipt['identity'].update(run_id='run-1', branch_ref='refs/heads/horde/run-1')
            inspect = {'task': {'status': 'blocked'},
                       'steps': [{'id': 'step-1', 'name': 'implement', 'state': 'failed'}],
                       'attempts': [{'id': 'other', 'step': 'step-2', 'state': 'running'}]}
            with patch.object(driver, 'bridge', side_effect=lambda operation, payload=None:
                              inspect if operation == 'inspect' else {'status': 'blocked'}) as bridge:
                with self.assertRaisesRegex(ValueError, 'active or uncertain'):
                    driver.recover()
            self.assertEqual([x.args[0] for x in bridge.call_args_list], ['inspect', 'summary'])

    def test_second_failed_revision_uses_new_attempt_after_first_recovery(self):
        with tempfile.TemporaryDirectory() as temporary:
            driver = self.driver(Path(temporary))
            driver.receipt['identity'].update(run_id='run-1', branch_ref='refs/heads/horde/run-1')
            round_number = [0]
            head_before = [COMMIT, 'd'*40]
            worker_before = ['a'*40, 'e'*40]
            worker_after = ['c'*40, '6'*40]
            run_after = ['d'*40, '7'*40]
            trees = ['f'*40, '8'*40]
            seen = []
            def bridge(operation, payload=None):
                index = round_number[0]
                attempt = f'attempt-{index}'
                worker = f'worker-{index}'
                step_name = 'implement' if index == 0 else 'feedback-'+'a'*20
                if operation == 'inspect':
                    return {'task': {'status': 'failed'},
                            'steps': [{'id': 'step-1', 'name': step_name, 'state': 'failed'}],
                            'attempts': [{'id': attempt, 'step': 'step-1', 'worker': worker,
                                          'state': 'failed', 'started': index}],
                            'workers': [{'id': worker, 'workspace':
                                '/workspace/.horde-workspaces/'+driver.project_id+'/run-1/'+worker}]}
                if operation == 'summary':
                    return {'status': 'failed', 'run': {'head_commit_sha': head_before[index],
                                                        'branch_ref': 'refs/heads/horde/run-1'}}
                self.assertEqual(operation, 'run_recover_step')
                seen.append(payload.copy())
                return {'recovered': True, 'task': 'run-1', 'step': step_name,
                        'worker_commit_sha': worker_after[index],
                        'run_head_sha': run_after[index], 'tree_sha': trees[index],
                        'branch_ref': 'refs/heads/horde/run-1',
                        'validation': payload['validation'],
                        'idempotency_key': payload['idempotency_key']}
            with patch.object(driver, 'bridge', side_effect=bridge), \
                 patch.object(driver, 'worker_head', side_effect=worker_before), \
                 patch.object(driver, 'integrated_tree', side_effect=trees), \
                 patch.object(driver, 'request', return_value={'id': 'observation'}):
                driver.recover()
                self.assertNotIn('recovery_request', driver.receipt)
                round_number[0] = 1
                driver.receipt['identity']['revision_step_id'] = 'feedback-'+'a'*20
                driver.recover()
            self.assertEqual(len(seen), 4)
            self.assertEqual(seen[0], seen[1])
            self.assertEqual(seen[2], seen[3])
            self.assertNotEqual(seen[0]['idempotency_key'], seen[2]['idempotency_key'])
            self.assertEqual(seen[2]['step'], 'feedback-'+'a'*20)
            self.assertEqual(seen[2]['expected_run_head'], run_after[0])
            self.assertEqual(driver.receipt['identity']['head_sha'], run_after[1])

    def test_recover_holds_when_integrated_tree_differs_from_receipt(self):
        with tempfile.TemporaryDirectory() as temporary:
            driver = self.driver(Path(temporary))
            driver.receipt['identity'].update(run_id='run-1', branch_ref='refs/heads/horde/run-1')
            driver.receipt['recovery_request'] = {
                'step': 'implement', 'expected_worker_head': COMMIT,
                'expected_run_head': 'e'*40,
                'validation': ['docker', 'build', '--target', 'checks', '.'],
                'idempotency_key': 'signals-round-1-system-recover-implement-attempt-1'}
            response = {'recovered': True, 'task': 'run-1', 'step': 'implement',
                        'worker_commit_sha': 'f'*40, 'run_head_sha': '1'*40,
                        'tree_sha': TREE, 'branch_ref': 'refs/heads/horde/run-1',
                        'validation': ['docker', 'build', '--target', 'checks', '.'],
                        'idempotency_key': driver.receipt['recovery_request']['idempotency_key']}
            with patch.object(driver, 'bridge', return_value=response), \
                 patch.object(driver, 'integrated_tree', return_value='9'*40):
                with self.assertRaisesRegex(ValueError, 'merged Run tree'):
                    driver.recover()
            self.assertFalse(any(x['stage'] == 'agent_change_recovered'
                                 for x in driver.receipt['stages']))

    def test_recover_rejects_unscoped_worker_without_git_or_http(self):
        with tempfile.TemporaryDirectory() as temporary:
            driver = self.driver(Path(temporary))
            driver.receipt['identity'].update(run_id='run-1', branch_ref='refs/heads/horde/run-1')
            inspect = {'task': {'status': 'failed'},
                       'steps': [{'id': 'step-1', 'name': 'implement', 'state': 'failed'}],
                       'attempts': [{'id': 'attempt-1', 'step': 'step-1',
                                     'worker': 'worker-1', 'state': 'failed', 'started': 100}],
                       'workers': [{'id': 'worker-1', 'workspace': '/workspace/notes'}]}
            summary = {'status': 'failed', 'run': {'head_commit_sha': COMMIT,
                                                  'branch_ref': 'refs/heads/horde/run-1'}}
            with patch.object(driver, 'bridge', side_effect=lambda op, payload=None:
                            {'inspect': inspect, 'summary': summary}[op]) as bridge, \
                 patch.object(driver, 'worker_head') as git_head:
                with self.assertRaisesRegex(ValueError, 'scoped'):
                    driver.recover()
            git_head.assert_not_called()
            self.assertEqual([x.args[0] for x in bridge.call_args_list], ['inspect', 'summary'])

    def test_promoter_requires_reviewed_release_and_preserves_digest(self):
        with tempfile.TemporaryDirectory() as temporary:
            driver = self.driver(Path(temporary))
            driver.receipt['identity'].update(run_id='run-1', head_sha=COMMIT,
                 tree_sha=TREE, artifact_digest=IMAGE)
            build = {'schema_version': 1, 'scope': 'foundry', 'project_id': driver.project_id,
                     'project_slug': 'system', 'component': 'signals', 'run_id': 'run-1',
                     'built_commit': COMMIT, 'tree_sha': TREE, 'platform': 'linux/arm64',
                     'image': IMAGE, 'artifact_digest': 'sha256:' + 'd'*64,
                     'recipe_hash': 'e'*64}
            build_path = Path(temporary) / 'build.json'; build_path.write_text(json.dumps(build))
            driver.receipt['build_receipt'] = str(build_path)
            driver.receipt['release_key'] = 'release-key'
            with patch('foundry_acceptance.promoter.fetch_release', return_value={
                 'state': 'succeeded', 'idempotency_key': 'release-key',
                 'commit_sha': COMMIT, 'validated_tree_sha': TREE,
                 'artifact_digest': IMAGE}) as release, \
                 patch('foundry_acceptance.promoter.promote') as promote:
                with self.assertRaisesRegex(ValueError, 'release is not verified'):
                    driver.promote(Path(temporary) / 'local')
            promote.assert_not_called()


if __name__ == '__main__':
    unittest.main()
