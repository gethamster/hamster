import importlib.util
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

SPEC=importlib.util.spec_from_file_location('local_git_acceptance',Path(__file__).parents[1]/'scripts/local_git_acceptance.py')
probe=importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(probe)

class GitAcceptanceTests(unittest.TestCase):
    def test_fixture_policy_grants_only_operator_and_prohibits_force_push(self):
        policy=probe.fixture_policy()
        self.assertEqual(policy['rules'][0]['effect']['protect']['bypass'],['operator'])
        self.assertEqual(policy['rules'][1]['effect']['protect']['bypass'],[])
        self.assertEqual(policy['rules'][1]['effect']['protect']['restricts'],['force-push'])

    def test_probe_uses_private_token_environment_not_command_arguments(self):
        with tempfile.TemporaryDirectory() as directory:
            state=Path(directory)/'local';state.mkdir()
            (state/'credentials.json').write_text(json.dumps({'scope':'local','git_operator':'private-token-not-for-logs'}))
            release=Path(directory)/'releases';release.mkdir();(release/'Cargo.toml').write_text('[package]');(release/'Cargo.lock').write_text('version = 4\n')
            calls=[]
            def execute(command,*args,**kwargs):
                calls.append((command,kwargs));return {'atomic_success':True,'changed_run_denied':True,'changed_main_denied':True,'non_fast_forward_denied':True,'fixture_main_preserved_after_denials':True}
            with patch.object(probe,'http_request',return_value=probe.fixture_policy()),patch.object(probe,'run_harness',side_effect=execute),patch.object(probe,'source_identity',return_value='a'*40):
                result=probe.acceptance('local',state,release,state/'receipt.json')
            self.assertTrue(result['fixture_removed']);self.assertEqual(len(calls),1)
            self.assertNotIn('private-token-not-for-logs',str(calls[0][0]))
            self.assertEqual(calls[0][1]['token'],'private-token-not-for-logs')
            self.assertIn('/local/git-acceptance-',result['fixture_remote'])
            self.assertNotIn('private-token-not-for-logs',(state/'receipt.json').read_text())

    def test_failed_live_check_cannot_report_pass(self):
        with tempfile.TemporaryDirectory() as directory:
            state=Path(directory);(state/'credentials.json').write_text(json.dumps({'scope':'local','git_operator':'private'}))
            with patch.object(probe,'http_request',return_value=probe.fixture_policy()),patch.object(probe,'run_harness',return_value={'atomic_success':False}),patch.object(probe,'source_identity',return_value='a'*40):
                with self.assertRaisesRegex(ValueError,'live Git acceptance did not pass'):
                    probe.acceptance('local',state,state,state/'receipt.json')
            self.assertFalse((state/'receipt.json').exists())

if __name__=='__main__':unittest.main()
