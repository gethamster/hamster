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
            self.assertEqual(signed['validation'], [['docker', 'build', '--target', 'checks', '.']])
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
            with patch.object(driver, 'bridge', return_value={'status': 'succeeded',
                 'run': {'head_commit_sha': COMMIT, 'branch_ref': 'refs/heads/horde/run-1'}}):
                with self.assertRaises(foundry.AwaitingProgress):
                    driver.wait(0)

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
