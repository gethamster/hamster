import importlib.util
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch


def load():
    spec = importlib.util.spec_from_file_location('local_build', Path(__file__).parents[1] / 'scripts/local_build.py')
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class LocalBuildTest(unittest.TestCase):
    def test_context_uses_committed_source_only(self):
        m = load()
        with tempfile.TemporaryDirectory() as tmp:
            repo, out = Path(tmp) / 'repo', Path(tmp) / 'out'
            repo.mkdir(); out.mkdir()
            subprocess.run(['git', 'init', '-q', str(repo)], check=True)
            subprocess.run(['git', '-C', str(repo), 'config', 'user.name', 'Test'], check=True)
            subprocess.run(['git', '-C', str(repo), 'config', 'user.email', 'test@example.test'], check=True)
            (repo / 'Dockerfile').write_text('FROM scratch\n')
            (repo / 'source.txt').write_text('committed')
            subprocess.run(['git', '-C', str(repo), 'add', '.'], check=True)
            subprocess.run(['git', '-C', str(repo), 'commit', '-qm', 'seed'], check=True)
            revision = subprocess.check_output(['git', '-C', str(repo), 'rev-parse', 'HEAD'], text=True).strip()
            (repo / 'source.txt').write_text('dirty')
            (repo / 'secret.env').write_text('untracked')
            tree, epoch = m.archive_source(repo, revision, out)
            self.assertEqual((out / 'source.txt').read_text(), 'committed')
            self.assertFalse((out / 'secret.env').exists())
            self.assertEqual(len(tree), 40)
            self.assertGreater(epoch, 0)

    def test_identity_reuse_rejects_wrong_source_or_architecture(self):
        m = load(); commit = 'a' * 40; tree = 'b' * 40
        image = {'Architecture': 'arm64', 'Os': 'linux', 'Config': {'Labels': {
            'org.opencontainers.image.revision': commit, 'sh.horde.tree': tree}}}
        m.verify_identity(image, commit, tree)
        for changed in ({**image, 'Architecture': 'amd64'}, {**image, 'Config': {'Labels': {}}}):
            with self.assertRaises(ValueError): m.verify_identity(changed, commit, tree)

    def test_build_command_is_explicit_native_and_records_identity(self):
        m = load()
        command = m.build_command('localhost:17350/app:git-'+'a'*40, 'Dockerfile', None, 'a'*40, 'b'*40, 123, {})
        self.assertIn('linux/arm64', command)
        self.assertIn('--load', command)
        self.assertIn('sh.horde.tree='+'b'*40, command)
        self.assertIn('SOURCE_DATE_EPOCH=123', command)
        self.assertNotIn('compose', command)

    def test_registry_scope_and_recipe_reject_unsafe_values(self):
        m = load()
        for value in ('example.com:5000', 'localhost:17350/other', 'user@localhost:17350'):
            with self.assertRaises(ValueError): m.validate_registry(value)
        self.assertEqual(m.validate_registry('localhost:17350'), 'localhost:17350')
        with self.assertRaises(ValueError): m.validate_relative('../Dockerfile')

    def test_recipe_target_and_arguments_are_part_of_reuse_identity(self):
        m = load()
        baseline = m.recipe_identity('Dockerfile', 'local', {'FEATURE': 'one'})
        for recipe, target, args in [('Otherfile', 'local', {'FEATURE': 'one'}),
                                     ('Dockerfile', 'cloud', {'FEATURE': 'one'}),
                                     ('Dockerfile', 'local', {'FEATURE': 'two'})]:
            self.assertNotEqual(baseline, m.recipe_identity(recipe, target, args))
        image = {'Architecture': 'arm64', 'Os': 'linux', 'Config': {'Labels': {
            'org.opencontainers.image.revision': 'a'*40, 'sh.horde.tree': 'b'*40,
            'sh.horde.recipe': baseline}}}
        m.verify_identity(image, 'a'*40, 'b'*40, baseline)
        with self.assertRaises(ValueError): m.verify_identity(image, 'a'*40, 'b'*40, 'c'*64)

    def test_component_binding_changes_recipe_and_cannot_be_relabelled(self):
        m = load()
        recipe = m.recipe_identity('Dockerfile', 'local', {}, 'signals')
        self.assertNotEqual(recipe, m.recipe_identity('Dockerfile', 'local', {}, 'discover'))
        self.assertNotEqual(recipe, m.recipe_identity('Dockerfile', 'local', {}))
        command = m.build_command('localhost:17350/system/signals:test', 'Dockerfile',
            'local', 'a'*40, 'b'*40, 123, {}, 'signals')
        self.assertIn('sh.horde.component=signals', command)
        image = {'architecture': 'arm64', 'os': 'linux', 'config': {'Labels': {
            'org.opencontainers.image.revision': 'a'*40, 'sh.horde.tree': 'b'*40,
            'sh.horde.recipe': recipe, 'sh.horde.component': 'signals'}}}
        m.verify_identity(image, 'a'*40, 'b'*40, recipe, 'signals')
        with self.assertRaises(ValueError):
            m.verify_identity(image, 'a'*40, 'b'*40, recipe, 'discover')
        with self.assertRaises(ValueError):
            m.recipe_identity('Dockerfile', 'local', {}, 'unknown')

    def test_new_artifact_admission_is_scoped_and_rejects_unknown_registry(self):
        m = load()
        with self.assertRaises(ValueError):
            m.admit_new_artifact('localhost:17550')
        with patch('importlib.util.spec_from_file_location') as spec, patch('importlib.util.module_from_spec') as module:
            instance = module.return_value
            instance.artifact_admission.return_value = {'admitted': True}
            m.admit_new_artifact('localhost:17350', Path('/tmp/foundry-state'))
            instance.artifact_admission.assert_called_once_with('foundry', Path('/tmp/foundry-state'))
            instance.artifact_admission.return_value = {'admitted': False}
            with self.assertRaises(ValueError):
                m.admit_new_artifact('localhost:17350', Path('/tmp/foundry-state'))


if __name__ == '__main__':
    unittest.main()
