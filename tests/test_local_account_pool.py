"""Local project account selection must remain grant-bound and single-slot."""
import importlib.util
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).parents[1]
sys.path.insert(0, str(ROOT/'scripts'))
SPEC = importlib.util.spec_from_file_location('local_account_pool', ROOT/'scripts/local_account_pool.py')
pool = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(pool)


class LocalAccountPoolTests(unittest.TestCase):
    FIRST = '7106cdb6-57d3-4d43-9391-003f427098ab'
    SECOND = 'a2647cbd-4ce3-46eb-97f9-f93f19df1efd'

    def config(self, account=None):
        content = 'concurrency = 1\nallow_commands = true\n[providers.codex]\nkind = "codex"\n'
        for role in pool.ROLES:
            content += f'[executors.{role}]\nprovider = "codex"\n'
            if account:
                content += f'account = "{account}"\n'
        return content

    def test_unpin_requires_two_eligible_accounts_and_keeps_one_slot(self):
        with self.assertRaisesRegex(ValueError, 'two authenticated'):
            pool.unpin_project(self.config(self.FIRST), [self.FIRST], 'hello')
        result = pool.unpin_project(self.config(self.FIRST), [self.FIRST, self.SECOND], 'hello')
        self.assertNotIn('account = ', result)
        self.assertIn('concurrency = 1', result)
        self.assertEqual(pool.unpin_project(result, [self.FIRST, self.SECOND], 'hello'), result)
        with self.assertRaisesRegex(ValueError, 'not eligible'):
            pool.unpin_project(self.config('aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa'),
                               [self.FIRST, self.SECOND], 'hello')
        with self.assertRaisesRegex(ValueError, 'one Local execution slot'):
            pool.unpin_project(self.config(self.FIRST).replace('concurrency = 1', 'concurrency = 2'),
                               [self.FIRST, self.SECOND], 'hello')

    def test_supported_configure_command_is_scoped_and_uses_private_stdin(self):
        with patch.object(pool, 'command') as command:
            pool.configure('container123', 'project-uuid', self.config())
            first, second = command.call_args_list
            self.assertEqual(first.args[:4], ('container123', 'python3', '-c', pool.STAGE))
            self.assertEqual(first.kwargs['input_text'], self.config())
            self.assertEqual(second.args[:6], ('container123', '/usr/local/bin/horde',
                                               '--data-dir', '/data/horde', '--project', 'project-uuid'))
            self.assertIn('configure', second.args)
            self.assertNotIn('auth.json', pool.PROBE.lower())
            self.assertNotIn('secret', pool.PROBE.lower())

    def test_local_scope_only_and_no_restart_when_all_projects_already_unpinned(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory)
            pool.local_stack.write_private(state/'credentials.json', {'scope': 'foundry'})
            with self.assertRaisesRegex(ValueError, 'Local-only'):
                pool.reconcile(state)
            pool.local_stack.write_private(state/'credentials.json', {'scope': 'local'})
            pool.local_stack.write_private(state/'images.json', {'images': {'deliver': 'pinned'}})
            snapshot = {'ready_account_ids': [self.FIRST, self.SECOND], 'project_concurrency': 1}
            with patch.object(pool.local_stack, 'scoped_container', return_value='container123'), \
                    patch.object(pool.local_stack, 'run', return_value='pinned'), \
                    patch.object(pool, 'project_snapshot', return_value=snapshot), \
                    patch.object(pool, 'command', return_value=self.config()), \
                    patch.object(pool, 'configure') as configure:
                receipt = pool.reconcile(state)
                self.assertFalse(receipt['deliver_restarted'])
                self.assertEqual(len(receipt['projects']), 3)
                configure.assert_not_called()

    def test_uncertain_configure_result_rolls_back_attempted_project(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory)
            pool.local_stack.write_private(state/'credentials.json', {'scope': 'local'})
            pool.local_stack.write_private(state/'images.json', {'images': {'deliver': 'pinned'}})
            snapshot = {'ready_account_ids': [self.FIRST, self.SECOND], 'project_concurrency': 1}
            with patch.object(pool.local_stack, 'scoped_container', return_value='container123'), \
                    patch.object(pool.local_stack, 'run', return_value='pinned'), \
                    patch.object(pool, 'project_snapshot', return_value=snapshot), \
                    patch.object(pool, 'command', return_value=self.config(self.FIRST)), \
                    patch.object(pool, 'configure', side_effect=[ValueError('response lost'), None]) as configure:
                with self.assertRaisesRegex(RuntimeError, 'previous project settings restored'):
                    pool.reconcile(state)
                self.assertEqual(configure.call_count, 2)
                self.assertNotIn('account = ', configure.call_args_list[0].args[2])
                self.assertIn('account = ', configure.call_args_list[1].args[2])


if __name__ == '__main__':
    unittest.main()
