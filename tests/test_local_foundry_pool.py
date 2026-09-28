"""Foundry pooling requires live, matching granted accounts and a narrow restart."""
import importlib.util
from pathlib import Path
import json
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).parents[1]
SPEC = importlib.util.spec_from_file_location('local_foundry_pool', ROOT / 'scripts/local_foundry_pool.py')
import sys
sys.path.insert(0, str(ROOT / 'scripts'))
pool = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(pool)


class FoundryPoolTests(unittest.TestCase):
    FIRST = 'c95bae07-769c-4e73-9945-6ccc17b27c40'
    SECOND = '0d7dcce7-2d5a-4a13-958e-56389a4e46f4'

    def snapshot(self, count=2, attempts=0, reservations=0):
        return {'ready_account_ids': [self.FIRST, self.SECOND][:count],
                'project_concurrency': 1, 'active_attempts': attempts,
                'unsettled_reservations': reservations, 'unsettled_allocations': 0, 'draining': None,
                'runtime_limit_override': None, 'runtime_env_concurrency': '1'}

    def test_ready_requires_two_matching_live_accounts_and_quiescence(self):
        with self.assertRaisesRegex(ValueError, 'two active'):
            pool.ready(self.snapshot(count=1))
        with self.assertRaisesRegex(ValueError, 'unsettled'):
            pool.ready(self.snapshot(attempts=1))
        with self.assertRaisesRegex(ValueError, 'unsettled'):
            pool.ready(self.snapshot(reservations=1))
        state = self.snapshot()
        state['unsettled_allocations'] = 1
        with self.assertRaisesRegex(ValueError, 'unsettled'):
            pool.ready(state)
        state = self.snapshot()
        state['runtime_limit_override'] = ['1']
        with self.assertRaisesRegex(ValueError, 'override'):
            pool.ready(state)
        self.assertEqual(pool.ready(self.snapshot()), [self.FIRST, self.SECOND])

    def test_private_env_slot_update_is_narrow(self):
        original = "HORDE_CONCURRENCY='1'\nSECRET='unchanged'\n"
        self.assertEqual(pool.env_slots(original, 2),
                         "HORDE_CONCURRENCY='2'\nSECRET='unchanged'\n")
        with self.assertRaisesRegex(ValueError, 'reconciliation'):
            pool.env_slots("SECRET='unchanged'\n", 2)

    def test_targeted_restart_has_no_build_pull_or_dependencies(self):
        with tempfile.TemporaryDirectory() as directory:
            with patch.object(pool.local_stack, 'compose_command', return_value=['docker', 'compose']) as compose, \
                    patch.object(pool.local_stack, 'run') as run, \
                    patch.object(pool.local_stack, 'scoped_container', return_value='abc'):
                self.assertEqual(pool.restart_deliver(Path(directory)), 'abc')
                command = run.call_args.args[0]
                self.assertEqual(command[-1], 'deliver')
                for option in ('--no-deps', '--no-build', '--pull', 'never', '--force-recreate'):
                    self.assertIn(option, command)
                compose.assert_called_once_with('foundry', Path(directory))

    def test_container_stage_has_no_credential_read_or_local_scope(self):
        self.assertNotIn('secret', pool.SNAPSHOT.lower())
        self.assertNotIn('auth.json', pool.SNAPSHOT)
        self.assertNotIn('hamster-local', pool.SNAPSHOT + pool.STAGE)

    def test_activation_with_one_account_stops_before_drain_or_config_write(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory)
            pool.local_stack.write_private(state/'credentials.json', {'scope': 'foundry'})
            pool.local_stack.write_private(state/'images.json', {'images': {'deliver': 'pinned-image'}})
            with patch.object(pool.local_stack, 'scoped_container', return_value='abc'), \
                    patch.object(pool.local_stack, 'run', return_value='pinned-image'), \
                    patch.object(pool, 'snapshot', return_value=self.snapshot(count=1)), \
                    patch.object(pool, 'horde') as horde:
                with self.assertRaisesRegex(ValueError, 'two active'):
                    pool.activate(state)
                horde.assert_not_called()
            self.assertFalse((state/'config/deliver.env').exists())

    def test_activation_failure_restores_config_and_leaves_local_untouched(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory)
            (state/'config').mkdir()
            pool.local_stack.write_private(state/'credentials.json', {'scope': 'foundry'})
            pool.local_stack.write_private(state/'images.json', {'images': {'deliver': 'pinned-image'}})
            original = 'concurrency = 1\n'
            for role in pool.local_stack.FOUNDRY_EXECUTOR_ROLES:
                original += f'[executors.{role}]\naccount = "{self.FIRST}"\n'
            env = "HORDE_CONCURRENCY='1'\nSECRET='unchanged'\n"
            (state/'config/deliver.env').write_text(env)
            (state/'compose.json').write_text('{"original":true}\n')
            def configured(container, contents):
                self.assertEqual(container, 'abc')
                self.assertIn('concurrency = ', contents)
            with patch.object(pool.local_stack, 'scoped_container', return_value='abc'), \
                    patch.object(pool.local_stack, 'run', return_value='pinned-image'), \
                    patch.object(pool, 'snapshot', return_value=self.snapshot()), \
                    patch.object(pool, 'command', return_value=original), \
                    patch.object(pool, 'horde') as horde, \
                    patch.object(pool, 'project_configure', side_effect=configured) as configure, \
                    patch.object(pool, 'project_update', side_effect=[ValueError('injected'), None]) as update, \
                    patch.object(pool, 'restart_deliver', return_value='abc') as restart:
                with self.assertRaisesRegex(RuntimeError, 'original configuration restored'):
                    pool.activate(state)
                self.assertEqual(configure.call_count, 2)
                self.assertEqual(update.call_count, 2)
                restart.assert_called_once_with(state.resolve())
                self.assertEqual([call.args[-2:] for call in horde.call_args_list],
                                 [('runtime', 'drain'), ('runtime', 'resume')])
            self.assertEqual((state/'config/deliver.env').read_text(), env)
            self.assertEqual((state/'compose.json').read_text(), '{"original":true}\n')


if __name__ == '__main__':
    unittest.main()
