"""Dependency identity and archive safety at the public preparation entrypoints."""
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile
import unittest
from unittest.mock import patch

SPEC = importlib.util.spec_from_file_location('preparation', Path(__file__).resolve().parents[1] / 'preparation.py')
prep = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(prep)
RUNTIME = {'platform': 'linux/arm64', 'base_image': 'example/base@sha256:' + 'a' * 64,
           'implementation': 'b' * 64, 'repository_name': 'sample'}


class PreparationTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.repo = self.root / 'repo'
        self.repo.mkdir()

    def write(self, name, contents):
        path = self.repo / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(contents)
        return path

    def node(self):
        self.write('package.json', '{"name":"sample","dependencies":{"a":"1.0.0"}}')
        self.write('package-lock.json', '{"lockfileVersion":3,"packages":{}}')
        return prep.discover(self.repo, RUNTIME)['preparations'][0]

    def test_malformed_workspace_does_not_discard_another_ecosystem(self):
        self.node()
        self.write('python/pyproject.toml', '[project]\nname="bad"')
        self.write('python/uv.lock', '[[package]]\nsource = []')
        result = prep.discover(self.repo, RUNTIME)
        self.assertEqual([p['ecosystem'] for p in result['preparations']], ['node'])
        self.assertEqual(result['unsupported'][0]['ecosystem'], 'python')

    def test_git_inputs_are_immutable_and_credential_free(self):
        self.write('Cargo.toml', '[package]\nname="sample"\nversion="0.1.0"')
        commit = 'c' * 40
        self.write('Cargo.lock', '[[package]]\nname="dependency"\nversion="1.0"\nsource="git+https://example.com/team/repo?branch=main#' + commit + '"')
        descriptor = prep.discover(self.repo, RUNTIME)['preparations'][0]
        binding = descriptor['git_dependencies'][0]
        self.assertEqual(binding['remote'], 'https://example.com/team/repo')
        self.assertEqual(binding['commit'], commit)
        for source in ('https://example.com/team/repo#main',
                       'https://secret@example.com/team/repo#' + commit,
                       'ssh://git@example.com/team/repo#' + commit):
            self.write('Cargo.lock', '[[package]]\nsource="git+' + source + '"')
            result = prep.discover(self.repo, RUNTIME)
            self.assertEqual(result['preparations'], [])
            self.assertIn('immutable commit pins', result['unsupported'][0]['reason'])

    def test_source_edit_reuses_and_dependency_edit_invalidates(self):
        before = self.node()['fingerprint']
        self.write('index.js', 'console.log(1)')
        self.assertEqual(before, prep.discover(self.repo, RUNTIME)['preparations'][0]['fingerprint'])
        self.write('package.json', '{"name":"sample","dependencies":{"a":"2.0.0"}}')
        self.assertNotEqual(before, prep.discover(self.repo, RUNTIME)['preparations'][0]['fingerprint'])

    def test_tool_runtime_and_architecture_are_part_of_identity(self):
        before = self.node()['fingerprint']
        for update in ({'platform': 'linux/amd64'}, {'implementation': 'c' * 64},
                       {'base_image': 'example/base@sha256:' + 'd' * 64}, {'toolchains': {'node': '24.0.0'}}):
            with self.subTest(update=update):
                actual = prep.discover(self.repo, {**RUNTIME, **update})['preparations'][0]['fingerprint']
                self.assertNotEqual(before, actual)

    def test_local_dependency_source_invalidates(self):
        self.node()
        self.write('package.json', '{"dependencies":{"local":"file:./local"}}')
        self.write('local/package.json', '{"name":"local"}')
        self.write('local/index.js', 'exports.value = 1')
        before = prep.discover(self.repo, RUNTIME)['preparations'][0]['fingerprint']
        self.write('local/index.js', 'exports.value = 2')
        self.assertNotEqual(before, prep.discover(self.repo, RUNTIME)['preparations'][0]['fingerprint'])

    def test_local_sources_in_other_ecosystems_invalidate(self):
        cases = [
            ('rust', {'Cargo.toml': '[package]\nname="app"\nversion="0.1.0"\n[dependencies]\nhelper={path="helper"}',
                      'Cargo.lock': 'version=3', 'helper/Cargo.toml': '[package]\nname="helper"\nversion="0.1.0"'}, 'helper/src/lib.rs'),
            ('python', {'pyproject.toml': '[project]\nname="app"\n[tool.uv.sources]\nhelper={path="helper"}',
                        'uv.lock': 'version=1', 'helper/pyproject.toml': '[project]\nname="helper"'}, 'helper/helper.py'),
            ('node', {'package.json': '{"name":"app","dependencies":{"helper":"workspace:*"}}',
                      'pnpm-lock.yaml': 'lockfileVersion: 9', 'helper/package.json': '{"name":"helper"}'}, 'helper/index.js'),
        ]
        for ecosystem, files, source in cases:
            with self.subTest(ecosystem=ecosystem), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                for name, contents in {**files, source: 'one'}.items():
                    path = root / name
                    path.parent.mkdir(parents=True, exist_ok=True)
                    path.write_text(contents)
                before = prep.discover(root, RUNTIME)['preparations'][0]['fingerprint']
                (root / source).write_text('two')
                self.assertNotEqual(before, prep.discover(root, RUNTIME)['preparations'][0]['fingerprint'])

    def test_go_workspace_sibling_source_invalidates(self):
        self.write('go.work', 'go 1.27.3\nuse (\n./app\n./helper\n)')
        self.write('app/go.mod', 'module example.com/app\ngo 1.27.3')
        self.write('app/go.sum', '')
        self.write('helper/go.mod', 'module example.com/helper\ngo 1.27.3')
        self.write('helper/helper.go', 'package helper\nconst Value = 1')
        before = prep.discover(self.repo, RUNTIME)['preparations'][0]['fingerprint']
        self.write('helper/helper.go', 'package helper\nconst Value = 2')
        self.assertNotEqual(before, prep.discover(self.repo, RUNTIME)['preparations'][0]['fingerprint'])

    def test_four_ecosystems_and_nested_workspaces(self):
        self.node()
        self.write('python/pyproject.toml', '[project]\nname="example"\nversion="1.0"')
        self.write('python/uv.lock', 'version = 1')
        self.write('rust/Cargo.toml', '[package]\nname="example"\nversion="0.1.0"')
        self.write('rust/Cargo.lock', 'version = 4')
        self.write('go/go.mod', 'module example.com/sample\n\ngo 1.27.3\n')
        self.write('go/go.sum', 'example.com/lib v1.0.0 h1:abc\n')
        result = prep.discover(self.repo, RUNTIME)
        self.assertEqual({item['ecosystem'] for item in result['preparations']}, {'python', 'node', 'rust', 'go'})
        self.assertEqual(result['unsupported'], [])

    def test_unpinned_or_ambiguous_inputs_do_not_prepare(self):
        self.write('requirements.txt', 'requests>=2\n')
        self.assertEqual(prep.discover(self.repo, RUNTIME)['preparations'], [])
        self.write('requirements.txt', 'requests==2.32.0\n-c constraints.txt\n')
        self.write('constraints.txt', 'urllib3==2.0.0\n')
        self.assertEqual(len(prep.discover(self.repo, RUNTIME)['preparations']), 1)
        self.node()
        self.write('yarn.lock', '# second manager')
        result = prep.discover(self.repo, RUNTIME)
        self.assertEqual({item['ecosystem'] for item in result['preparations']}, {'python'})
        self.assertTrue(any('ambiguous' in item['reason'] for item in result['unsupported']))

    def package(self):
        descriptor = self.node()
        cache = self.root / 'cache'
        source = cache / '.npm/_cacache/content-v2/first'
        source.parent.mkdir(parents=True)
        source.write_bytes(b'package bytes')
        output = self.root / 'output'
        manifest = prep.pack(cache, descriptor, output)
        return manifest, output / 'dependencies.tar.gz'

    def test_restore_is_verified_and_preserves_existing_cache(self):
        manifest, archive = self.package()
        sandbox = self.root / 'sandbox'
        existing = sandbox / '.npm/_cacache/content-v2/existing'
        existing.parent.mkdir(parents=True)
        existing.write_bytes(b'kept')
        result = prep.restore(self.repo, RUNTIME, manifest, archive, sandbox)
        self.assertEqual(result['status'], 'reused')
        self.assertEqual(existing.read_bytes(), b'kept')
        self.assertEqual(existing.with_name('first').read_bytes(), b'package bytes')
        # Repeated application has no partial copies and keeps existing entries.
        prep.restore(self.repo, RUNTIME, manifest, archive, sandbox)
        self.assertEqual(list(sandbox.glob('.dependency-restore-*')), [])

    def test_interrupted_install_rolls_back_only_new_entries(self):
        manifest, archive = self.package()
        real_install = prep.atomic_install
        def interrupted(*args):
            real_install(*args)
            raise TimeoutError('interrupted after atomic install')
        for existing_cache in (False, True):
            with self.subTest(existing_cache=existing_cache):
                sandbox = self.root / ('existing' if existing_cache else 'fresh')
                sandbox.mkdir()
                existing = sandbox / '.npm/_cacache/content-v2/existing'
                if existing_cache:
                    existing.parent.mkdir(parents=True)
                    existing.write_bytes(b'kept')
                with patch.object(prep, 'atomic_install', side_effect=interrupted):
                    with self.assertRaises(TimeoutError):
                        prep.restore(self.repo, RUNTIME, manifest, archive, sandbox)
                self.assertFalse(existing.with_name('first').exists())
                if existing_cache:
                    self.assertEqual(existing.read_bytes(), b'kept')
                else:
                    self.assertFalse((sandbox / '.npm/_cacache').exists())
                self.assertEqual(list(sandbox.glob('.dependency-restore-*')), [])

    def test_corruption_and_wrong_checkout_do_not_restore(self):
        manifest, archive = self.package()
        sandbox = self.root / 'sandbox'
        sandbox.mkdir()
        archive.write_bytes(archive.read_bytes() + b'corruption')
        with self.assertRaisesRegex(ValueError, 'size'):
            prep.restore(self.repo, RUNTIME, manifest, archive, sandbox)
        self.assertEqual(list(sandbox.iterdir()), [])

    def test_digest_and_checkout_mismatch_reject_before_installation(self):
        manifest, archive = self.package()
        sandbox = self.root / 'sandbox'
        sandbox.mkdir()
        original = archive.read_bytes()
        archive.write_bytes(bytes([original[0] ^ 1]) + original[1:])
        with self.assertRaisesRegex(ValueError, 'digest'):
            prep.restore(self.repo, RUNTIME, manifest, archive, sandbox)
        archive.write_bytes(original)
        self.write('package-lock.json', '{"lockfileVersion":3,"packages":{"changed":{}}}')
        with self.assertRaisesRegex(ValueError, 'checkout'):
            prep.restore(self.repo, RUNTIME, manifest, archive, sandbox)
        self.assertEqual(list(sandbox.iterdir()), [])

    def test_artifact_limits_fail_without_installing_or_leaving_an_archive(self):
        manifest, archive = self.package()
        sandbox = self.root / 'sandbox'
        sandbox.mkdir()
        for bound in ('MAX_ARCHIVE_BYTES', 'MAX_EXPANDED_BYTES', 'MAX_FILES'):
            with self.subTest(bound=bound), patch.object(prep, bound, 0):
                with self.assertRaises(ValueError):
                    prep.restore(self.repo, RUNTIME, manifest, archive, sandbox)
                output = self.root / ('oversized-' + bound)
                with self.assertRaises(ValueError):
                    prep.pack(self.root / 'cache', manifest, output)
                self.assertFalse((output / 'dependencies.tar.gz').exists())
        self.assertEqual(list(sandbox.iterdir()), [])

    def test_export_excludes_credentials_and_pnpm_checkout_pointers(self):
        descriptor = self.node()
        cache = self.root / 'cache'
        for name in ('.npm/_cacache/content/package', '.npm/_cacache/credentials.toml', '.npmrc'):
            path = cache / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text('data')
        output = self.root / 'output'
        prep.pack(cache, descriptor, output)
        with tarfile.open(output / 'dependencies.tar.gz') as archive:
            self.assertEqual(archive.getnames(), ['.npm/_cacache/content/package'])
        projects = cache / '.pnpm-store/v11/projects'
        projects.mkdir(parents=True)
        (projects / 'checkout').symlink_to(self.repo, target_is_directory=True)
        package = cache / '.pnpm-store/v11/files/package'
        package.parent.mkdir()
        package.write_text('reusable')
        self.assertEqual([name for _, name in prep.cache_files(cache, ['.pnpm-store'])],
                         ['.pnpm-store/v11/files/package'])

    def test_rejects_unsafe_archives_even_with_correct_digest(self):
        descriptor = self.node()
        sandbox = self.root / 'sandbox'
        sandbox.mkdir()
        for name, typecode in (('../escape', tarfile.REGTYPE), ('.npm/_cacache/link', tarfile.SYMTYPE),
                               ('.cargo/config.toml', tarfile.REGTYPE), ('.npm/_cacache/fifo', tarfile.FIFOTYPE)):
            with self.subTest(name=name):
                archive = self.root / 'unsafe.tar.gz'
                with tarfile.open(archive, 'w:gz') as output:
                    entry = tarfile.TarInfo(name)
                    entry.type = typecode
                    entry.linkname = '/tmp/escape'
                    entry.size = 1 if typecode == tarfile.REGTYPE else 0
                    output.addfile(entry, io.BytesIO(b'x') if entry.size else None)
                manifest = {**descriptor, 'cache_roots': prep.CACHE_ROOTS['npm'],
                            'archive': {'size': archive.stat().st_size, 'sha256': prep.digest_file(archive),
                                        'unpacked_size': entry.size, 'files': 1}}
                with self.assertRaises(ValueError):
                    prep.restore(self.repo, RUNTIME, manifest, archive, sandbox)
                self.assertEqual(list(sandbox.iterdir()), [])

    def test_rejects_existing_destination_symlink(self):
        manifest, archive = self.package()
        sandbox = self.root / 'sandbox'
        sandbox.mkdir()
        outside = self.root / 'outside'
        outside.mkdir()
        (sandbox / '.npm').symlink_to(outside, target_is_directory=True)
        with self.assertRaisesRegex(ValueError, 'symlink'):
            prep.restore(self.repo, RUNTIME, manifest, archive, sandbox)
        self.assertEqual(list(outside.iterdir()), [])

    def test_materializes_internal_uv_cache_symlinks(self):
        self.write('pyproject.toml', '[project]\nname="sample"\nversion="1.0"')
        self.write('uv.lock', 'version=1')
        descriptor = prep.discover(self.repo, RUNTIME)['preparations'][0]
        cache = self.root / 'cache'
        target = cache / '.cache/uv/archive-v0/id/pkg.py'
        target.parent.mkdir(parents=True)
        target.write_bytes(b'pass')
        link = cache / '.cache/uv/wheels-v5/pkg'
        link.parent.mkdir(parents=True)
        link.symlink_to('../archive-v0/id', target_is_directory=True)
        output = self.root / 'output'
        manifest = prep.pack(cache, descriptor, output)
        sandbox = self.root / 'sandbox'
        sandbox.mkdir()
        prep.restore(self.repo, RUNTIME, manifest, output / 'dependencies.tar.gz', sandbox)
        restored = sandbox / '.cache/uv/wheels-v5/pkg/pkg.py'
        self.assertEqual(restored.read_bytes(), b'pass')
        self.assertFalse(restored.parent.is_symlink())

    def test_restored_cargo_git_database_opens_without_its_config(self):
        """Foundry, 13 November 2026: a thread ran `cargo fetch --offline --locked` on a
        restored cache that held every object of a locked Git dependency and failed:
        the archive drops empty directories, so the database had no `refs` and Git
        (and Cargo's libgit2) did not see a repository there."""
        self.write('Cargo.toml', '[package]\nname="sample"\nversion="0.1.0"')
        self.write('Cargo.lock', 'version = 4')
        descriptor = prep.discover(self.repo, RUNTIME)['preparations'][0]
        cache = self.root / 'cache'
        database = cache / '.cargo/git/db/adam-3620757ced458e49'
        source = self.root / 'adam'
        git = lambda *args, **kwargs: subprocess.run(['git', *args], check=True, capture_output=True,
                                                     text=True, env={'GIT_CONFIG_GLOBAL': '/dev/null',
                                                                     'GIT_CONFIG_NOSYSTEM': '1',
                                                                     'PATH': os.environ['PATH']}, **kwargs)
        git('init', '-q', str(source))
        (source / 'lib.rs').write_text('pub fn adam() {}\n')
        git('-C', str(source), 'add', '.')
        git('-C', str(source), '-c', 'user.name=t', '-c', 'user.email=t@t', 'commit', '-qm', 'adam')
        commit = git('-C', str(source), 'rev-parse', 'HEAD').stdout.strip()
        git('init', '-q', '--bare', str(database))
        git('-C', str(database), 'fetch', '-q', str(source), f'{commit}:refs/commit/{commit}')
        git('-C', str(database), 'update-ref', '-d', f'refs/commit/{commit}')
        (database / 'hooks/post-checkout').write_text('#!/bin/sh\nexit 1\n')
        output = self.root / 'output'
        manifest = prep.pack(cache, descriptor, output)
        archive = output / 'dependencies.tar.gz'
        with tarfile.open(archive) as packed:
            names = packed.getnames()
        self.assertFalse(any(name.endswith(('/config', '/post-checkout')) or '/refs/' in name for name in names))
        for existing_cache in (False, True):
            with self.subTest(existing_cache=existing_cache):
                sandbox = self.root / ('existing' if existing_cache else 'fresh')
                (sandbox / ('.cargo/git/db' if existing_cache else '')).mkdir(parents=True)
                prep.restore(self.repo, RUNTIME, manifest, archive, sandbox)
                restored = sandbox / database.relative_to(cache)
                git('--git-dir', str(restored), 'cat-file', '-e', f'{commit}^{{commit}}')
                self.assertFalse((restored / 'config').exists())
                self.assertFalse((restored / 'hooks').exists())

    def test_boot_restores_only_matching_authorized_receipts(self):
        manifest, archive = self.package()
        sandbox = self.root / 'sandbox'
        clone = sandbox / 'repos/sample'
        clone.mkdir(parents=True)
        for path in self.repo.iterdir():
            (clone / path.name).write_bytes(path.read_bytes())
        boot = sandbox / '.system-minion/current/dependencies'
        build_id = 'c' * 64
        staged = boot / build_id
        staged.mkdir(parents=True)
        (staged / 'dependencies.tar.gz').write_bytes(archive.read_bytes())
        (staged / 'manifest.json').write_bytes(prep.canonical(manifest))
        artifacts = [{'name': name, 'size': (staged / name).stat().st_size,
                      'sha256': prep.digest_file(staged / name)}
                     for name in ('manifest.json', 'dependencies.tar.gz')]
        (boot / 'base-image').write_text(RUNTIME['base_image'])
        (boot / 'remaining-seconds').write_text('30')
        (boot / 'index.json').write_text(json.dumps([{'repository': {'fullName': 'owner/sample'},
            'build_id': build_id, 'artifacts': artifacts,
            'preparation': {'runtime': RUNTIME, 'fingerprint': manifest['fingerprint']}}]))
        with patch.object(prep.host_platform, 'system', return_value='Linux'), patch.object(prep.host_platform, 'machine', return_value='aarch64'):
            result = prep.restore_boot(boot, sandbox)
        self.assertEqual(result['status'], 'reused')
        self.assertTrue((sandbox / '.npm/_cacache/content-v2/first').is_file())
        self.assertEqual(json.loads((sandbox / '.system-minion/dependency-preparation.json').read_text())['status'], 'reused')
        with patch.object(prep.host_platform, 'system', return_value='Linux'), patch.object(prep.host_platform, 'machine', return_value='x86_64'):
            result = prep.restore_boot(boot, sandbox)
        self.assertEqual(result['status'], 'installing_normally')
        self.assertIn('platform', result['preparations'][0]['reason'])


    def test_restore_timeout_leaves_no_staging_directory(self):
        manifest, archive = self.package()
        sandbox = self.root / 'sandbox'
        sandbox.mkdir()
        with patch.object(prep.time, 'monotonic', side_effect=[0, 100]), self.assertRaises(TimeoutError):
            prep.restore(self.repo, RUNTIME, manifest, archive, sandbox, timeout=0.001)
        self.assertEqual(list(sandbox.glob('.dependency-restore-*')), [])


if __name__ == '__main__':
    unittest.main()
