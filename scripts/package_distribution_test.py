"""Archive/provenance regressions; no builds, executables, installs or credentials."""
import copy
import errno
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import shutil
import stat
import struct
import subprocess
import tarfile
import tempfile
from types import SimpleNamespace
import unittest
from unittest import mock
import sys

SPEC = importlib.util.spec_from_file_location('package_distribution', Path(__file__).with_name('package-distribution.py'))
PACKAGE = importlib.util.module_from_spec(SPEC)
# The packaging module must be importable without building or parsing CLI arguments.
SPEC.loader.exec_module(PACKAGE)


class CliArchiveTests(unittest.TestCase):
    def test_agent_execution_profile_maps_to_installation_scope(self):
        self.assertEqual(PACKAGE.agent_scope('local'), 'local')
        self.assertEqual(PACKAGE.agent_scope('studio'), 'standalone')
        with self.assertRaisesRegex(ValueError, 'execution profile'):
            PACKAGE.agent_scope('unconfigured')

    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.repo = self.root / 'repo'
        self.repo.mkdir()
        self.git('init', '-q')
        self.git('config', 'user.email', 'fixture@example.invalid')
        self.git('config', 'user.name', 'Fixture')
        (self.repo / 'compiled.rs').write_text('reviewed source\n')
        self.git('add', '.')
        self.git('commit', '-qm', 'fixture source')
        self.source = self.git('rev-parse', 'HEAD')
        self.target = 'aarch64-unknown-linux-gnu'
        self.members = {}
        for name in ('system',):
            data = bytearray(32)
            data[:6] = b'\x7fELF\x02\x01'
            data[18:20] = struct.pack('<H', 183)
            self.members['bin/' + name] = bytes(data) + name.encode()
        self.write_archive()

    def git(self, *args):
        return subprocess.check_output(['git', '-C', str(self.repo), *args], text=True).strip()

    def write_archive(self, extra=None, mode=0o755, extra_data=b'x', directories=()):
        archive = self.root / 'helper.tar.gz'
        with tarfile.open(archive, 'w:gz') as tar:
            for name in directories:
                directory = tarfile.TarInfo(name)
                directory.type, directory.mode = tarfile.DIRTYPE, mode
                tar.addfile(directory)
            for name, data in self.members.items():
                member = tarfile.TarInfo(name)
                member.size, member.mode = len(data), mode
                tar.addfile(member, io.BytesIO(data))
            if extra is not None:
                tar.addfile(extra, io.BytesIO(extra_data) if extra.isfile() else None)
        artifact = {
            'archive': str(archive), 'sha256': hashlib.sha256(archive.read_bytes()).hexdigest(),
            'bytes': archive.stat().st_size, 'sourceCommit': self.source, 'platform': 'linux/arm64',
            'assembledConsumerQualified': False,
            'members': {name: {'sha256': hashlib.sha256(data).hexdigest(), 'bytes': len(data)}
                        for name, data in self.members.items()},
        }
        self.evidence = {'sourceCommit': self.source, 'artifacts': {'system-helper': artifact},
                         'ownerCredentialsUsed': False, 'modelInvocations': 0}
        self.path = self.root / 'production-evidence.json'
        self.save()

    def save(self):
        self.path.write_text(json.dumps(self.evidence))

    def load(self, values=None):
        return PACKAGE.load_cli_overrides(values or [self.target + '=' + str(self.path)], self.git('rev-parse', 'HEAD'), self.repo)

    def test_reused_cli_keeps_its_verified_bytes_without_a_build(self):
        overrides = self.load()
        destination = self.root / 'staged'
        destination.mkdir()
        with mock.patch.object(PACKAGE, 'local_cli_target', return_value=self.target), \
                mock.patch.object(PACKAGE.subprocess, 'run', side_effect=AssertionError('no build or execution')):
            binary = PACKAGE.stage_reused_cli(self.target, overrides, destination)
        self.assertEqual(binary.read_bytes(), self.members['bin/system'])
        self.assertTrue(binary.stat().st_mode & 0o100)
        self.assertEqual(overrides[self.target]['sourceCommit'], self.source)

    def test_reused_cli_rejects_missing_evidence_wrong_host_and_changed_bytes(self):
        overrides = self.load()
        with mock.patch.object(PACKAGE, 'local_cli_target', return_value='x86_64-apple-darwin'):
            with self.assertRaisesRegex(ValueError, 'packaging host'):
                PACKAGE.stage_reused_cli(self.target, overrides, self.root)
        with mock.patch.object(PACKAGE, 'local_cli_target', return_value=self.target):
            with self.assertRaisesRegex(ValueError, 'evidence'):
                PACKAGE.stage_reused_cli(self.target, {}, self.root)
            self.members['bin/system'] += b'tampered'
            self.write_archive()
            with self.assertRaisesRegex(ValueError, 'changed after verification'):
                PACKAGE.stage_reused_cli(self.target, overrides, self.root)

    def test_application_source_is_independent_and_exact(self):
        root, identity = PACKAGE.application_source(self.repo, self.source)
        self.assertEqual(root, self.repo.resolve())
        self.assertEqual(identity, {'commit': self.source, 'tree': self.git('rev-parse', 'HEAD^{tree}')})
        with self.assertRaisesRegex(ValueError, 'selected commit'):
            PACKAGE.application_source(self.repo, 'f' * 40)
        (self.repo / 'compiled.rs').write_text('uncommitted')
        with self.assertRaisesRegex(ValueError, 'clean committed'):
            PACKAGE.application_source(self.repo, self.source)

    def test_reuse_cli_main_reaches_export_without_cargo_or_rustc(self):
        directory = self.repo / 'distribution'
        directory.mkdir()
        (directory / 'release.json').write_text(json.dumps({'version':'0.1.12-native.2','repository':'gethamster/system'}))
        self.git('add', '.'); self.git('commit', '-qm', 'fixture release metadata')
        self.source = self.git('rev-parse', 'HEAD'); self.write_archive()
        images = self.root / 'images.json'; images.write_text('{"images":{}}')
        argv = ['package-distribution', '--output', str(self.root/'output'), '--images', str(images),
                '--agent-package', str(self.root/'agent.tar.gz'), '--studio-binary', str(self.root/'studio'),
                '--studio-source-repo', str(self.repo), '--cli-archive', self.target+'='+str(self.path),
                '--reuse-cli', self.target, '--version', '0.1.18-production.1']
        run = PACKAGE.run
        def in_fixture(*args, **kwargs):
            return run(*args, cwd=kwargs.get('cwd', self.repo))
        with mock.patch.object(PACKAGE, 'ROOT', self.repo), mock.patch.object(PACKAGE, 'run', side_effect=in_fixture) as commands, \
                mock.patch.object(PACKAGE, 'local_cli_target', return_value=self.target), \
                mock.patch.object(PACKAGE, 'export_resources', side_effect=RuntimeError('reached verified export')) as export, \
                mock.patch.object(PACKAGE.subprocess, 'run', wraps=subprocess.run) as executed, \
                mock.patch.object(sys, 'argv', argv):
            with self.assertRaisesRegex(RuntimeError, 'reached verified export'):
                PACKAGE.main()
        self.assertEqual(export.call_args.args[2], '0.1.18-production.1')
        self.assertFalse(any(call.args[0] in ('cargo', 'rustc') for call in commands.call_args_list))
        self.assertFalse(any(call.args[0][0] in ('cargo', 'rustc') for call in executed.call_args_list))

    def test_studio_archive_names_its_source_revision_beside_the_executable(self):
        app = self.root / 'app'
        (app / 'apps/studio/web/dist').mkdir(parents=True)
        (app / 'apps/studio/server/crates/studio-db/migrations').mkdir(parents=True)
        (self.root / 'studio').write_bytes(b'studio')
        (self.root / 'LICENSE').write_text('license')
        archive = self.root / 'studio.tar.gz'
        PACKAGE.studio_archive(archive, self.root / 'studio', 'a' * 40, app, self.root / 'LICENSE')
        with tarfile.open(archive) as members:
            self.assertEqual(members.extractfile('bin/studio.revision').read(), b'a' * 40 + b'\n')
            self.assertEqual(members.extractfile('bin/studio').read(), b'studio')
        with self.assertRaisesRegex(ValueError, 'Studio source commit'):
            PACKAGE.studio_archive(self.root / 'other.tar.gz', self.root / 'studio', '', app, self.root / 'LICENSE')

    def test_release_version_override_does_not_change_source_metadata(self):
        directory = self.repo / 'distribution'
        directory.mkdir()
        path = directory / 'release.json'
        original = {'version': '0.1.12-native.2', 'repository': 'gethamster/system'}
        path.write_text(json.dumps(original))
        self.assertEqual(PACKAGE.release_metadata(self.repo, '0.1.18-production.1'),
                         {**original, 'version': '0.1.18-production.1'})
        self.assertEqual(json.loads(path.read_text()), original)
        for version in ('../old', '', 'v0.1.18', '0.1.18/unsafe'):
            with self.assertRaisesRegex(ValueError, 'version'):
                PACKAGE.release_metadata(self.repo, version)

    def test_cli_license_is_preserved_and_bound_to_its_source_commit(self):
        content = b'Apache 2.0 with Commons Clause fixture\n'
        (self.repo / 'LICENSE').write_bytes(content)
        self.git('add', 'LICENSE')
        self.git('commit', '-qm', 'license fixture')
        self.source = self.git('rev-parse', 'HEAD')
        self.members['LICENSE'] = content
        self.write_archive()
        result = self.load()[self.target]
        self.assertEqual(result['artifact']['members']['LICENSE']['sha256'], hashlib.sha256(content).hexdigest())
        del self.members['LICENSE']
        self.write_archive()
        with self.assertRaisesRegex(ValueError, 'provenance members differ'):
            self.load()
        self.members['LICENSE'] = b'wrong license\n'
        self.write_archive()
        with self.assertRaisesRegex(ValueError, 'license differs'):
            self.load()

    def test_real_archive_override_keeps_catalogs_and_binds_original_source(self):
        old_archive = self.root / 'retained-helper.tar.gz'
        old_archive.write_bytes((self.root / 'helper.tar.gz').read_bytes())
        old_hash = hashlib.sha256(old_archive.read_bytes()).hexdigest()
        catalog = {'schemaVersion': 1, 'completeSystem': True, 'profile': {'artifacts': {
            'system-helper': {'archive': old_archive.name, 'sha256': old_hash,
                              'bytes': old_archive.stat().st_size, 'sourceCommit': 'b' * 40,
                              'platform': {'os': 'linux', 'architecture': 'arm64'}}}}}
        catalog_path = self.root / 'catalog.json'
        catalog_path.write_text(json.dumps(catalog))
        original_catalog = catalog_path.read_bytes()
        self.members['bin/system'] += b'new compiled CLI'
        self.write_archive()
        out = self.root / 'out'
        out.mkdir()
        catalogs, defaults = PACKAGE.package_native_catalogs(['local=' + str(catalog_path)], out, '0.1.3')
        catalog_bytes = (out / catalogs['local/linux-arm64']['asset']).read_bytes()
        self.assertNotEqual(catalog_bytes, original_catalog)
        self.assertEqual(catalogs['local/linux-arm64']['sha256'], hashlib.sha256(catalog_bytes).hexdigest())
        retained = copy.deepcopy(defaults)
        result = PACKAGE.apply_cli_overrides(defaults, self.load(), out, '0.1.3')
        self.assertEqual(defaults, retained)
        self.assertEqual(catalog_path.read_bytes(), original_catalog)
        self.assertEqual((out / catalogs['local/linux-arm64']['asset']).read_bytes(), catalog_bytes)
        retained_artifact = json.loads(catalog_bytes)['profile']['artifacts']['system-helper']
        self.assertEqual(retained_artifact['sourceCommit'], 'b' * 40)
        self.assertEqual(retained_artifact['sha256'], old_hash)
        self.assertEqual((out / retained_artifact['archive']).read_bytes(), old_archive.read_bytes())
        chosen = result[self.target]
        self.assertEqual(chosen['sourceCommit'], self.source)
        self.assertEqual((out / chosen['asset']).read_bytes(), (self.root / 'helper.tar.gz').read_bytes())
        provenance = json.loads((out / chosen['provenance']).read_text())
        self.assertEqual(provenance['sourceCommit'], self.source)
        self.assertEqual(provenance['sourceTree'], self.git('rev-parse', self.source + '^{tree}'))
        self.assertEqual(provenance['artifact']['members'], self.evidence['artifacts']['system-helper']['members'])
        self.assertFalse(provenance['artifact']['assembledConsumerQualified'])
        self.assertEqual(provenance['evidenceSha256'], hashlib.sha256(self.path.read_bytes()).hexdigest())

    def test_x64_cli_retains_declared_runtime_library_with_exact_provenance(self):
        self.target = 'x86_64-unknown-linux-gnu'
        binary = bytearray(self.members['bin/system'])
        binary[18:20] = struct.pack('<H', 62)
        library = bytearray(64)
        library[:7] = b'\x7fELF\x02\x01\x01'
        library[16:20] = struct.pack('<HH', 3, 62)
        self.members = {'bin/system': bytes(binary), 'lib/libgcc_s.so.1': bytes(library)}
        self.write_archive(directories=('bin', 'lib'))
        self.evidence['artifacts']['system-helper']['platform'] = 'linux/amd64'
        self.save()
        verified = self.load()
        out = self.root / 'out'; out.mkdir()
        result = PACKAGE.apply_cli_overrides({}, verified, out, '0.1.3')
        self.assertEqual((out / result[self.target]['asset']).read_bytes(), (self.root / 'helper.tar.gz').read_bytes())
        self.assertEqual(verified[self.target]['artifact']['members']['lib/libgcc_s.so.1'],
                         self.evidence['artifacts']['system-helper']['members']['lib/libgcc_s.so.1'])
        for offset, value in [(16, struct.pack('<H', 2)), (18, struct.pack('<H', 183)), (0, b'bad!')]:
            broken = bytearray(library); broken[offset:offset + len(value)] = value
            self.members['lib/libgcc_s.so.1'] = bytes(broken)
            self.write_archive(); self.evidence['artifacts']['system-helper']['platform'] = 'linux/amd64'; self.save()
            with self.subTest(offset=offset), self.assertRaisesRegex(ValueError, 'runtime library'):
                self.load()
        self.members['lib/libgcc_s.so.1'] = bytes(library)
        self.write_archive(); self.evidence['artifacts']['system-helper']['platform'] = 'linux/amd64'
        self.evidence['artifacts']['system-helper']['members']['lib/libgcc_s.so.1']['sha256'] = '0' * 64
        self.save()
        with self.assertRaisesRegex(ValueError, 'hash differs'): self.load()
        self.target = 'aarch64-unknown-linux-gnu'
        self.write_archive()
        with self.assertRaisesRegex(ValueError, 'provenance members differ'): self.load()

    def test_only_unique_declared_member_parent_directories_are_accepted(self):
        self.write_archive(directories=('bin',))
        self.load()
        for directories in [('bin', 'bin'), ('unknown',), ('../bin',), ('/bin',)]:
            self.write_archive(directories=directories)
            with self.subTest(directories=directories), self.assertRaises(ValueError): self.load()
        self.write_archive(directories=('bin',), mode=0o4755)
        with self.assertRaises(ValueError): self.load()

    def test_already_named_native_catalog_keeps_exact_signed_bytes(self):
        archive = self.root / 'helper.tar.gz'
        artifact = self.evidence['artifacts']['system-helper']
        name = 'system-native-local-linux-arm64-system-helper-' + artifact['sha256'][:16] + '.tar.gz'
        PACKAGE.copy_archive(archive, self.root / name)
        catalog = {'schemaVersion': 1, 'completeSystem': True, 'profile': {'artifacts': {
            'system-helper': {'archive': name, 'sha256': artifact['sha256'],
                             'bytes': artifact['bytes'], 'sourceCommit': self.source,
                             'platform': {'os': 'linux', 'architecture': 'arm64'}}}}}
        path = self.root / 'signed-catalog.json'
        original = (json.dumps(catalog, indent=4) + '\n\n').encode()
        path.write_bytes(original)
        out = self.root / 'native'; out.mkdir()
        catalogs, _ = PACKAGE.package_native_catalogs(['local=' + str(path)], out, '0.1.16')
        result = catalogs['local/linux-arm64']
        self.assertEqual((out / result['asset']).read_bytes(), original)
        self.assertEqual(result['sha256'], hashlib.sha256(original).hexdigest())

    def test_published_postgresql_archive_alias_keeps_signed_catalog_bytes(self):
        archive = self.root / 'helper.tar.gz'
        pin = self.evidence['artifacts']['system-helper']
        name = 'system-native-local-linux-arm64-postgresql-' + pin['sha256'][:16] + '.tar.gz'
        PACKAGE.copy_archive(archive, self.root / name)
        catalog = {'schemaVersion': 1, 'completeSystem': True, 'profile': {'artifacts': {
            'postgres': {'archive': name, 'sha256': pin['sha256'], 'bytes': pin['bytes'],
                         'sourceCommit': self.source, 'platform': {'os': 'linux', 'architecture': 'arm64'}}}}}
        path = self.root / 'native.json'; original = (json.dumps(catalog, indent=4) + '\n\n').encode(); path.write_bytes(original)
        out = self.root / 'native'; out.mkdir()
        catalogs, _ = PACKAGE.package_native_catalogs(['local=' + str(path)], out, '0.1.16')
        self.assertEqual((out / catalogs['local/linux-arm64']['asset']).read_bytes(), original)
        self.assertEqual((out / name).read_bytes(), archive.read_bytes())
        catalog['profile']['artifacts']['postgres']['archive'] = name.replace('local-', 'standalone-')
        PACKAGE.copy_archive(archive, self.root / catalog['profile']['artifacts']['postgres']['archive'])
        path.write_text(json.dumps(catalog)); other = self.root / 'renamed'; other.mkdir()
        changed, _ = PACKAGE.package_native_catalogs(['local=' + str(path)], other, '0.1.16')
        rewritten = json.loads((other / changed['local/linux-arm64']['asset']).read_text())
        self.assertEqual(rewritten['profile']['artifacts']['postgres']['archive'], name.replace('postgresql-', 'postgres-'))

    def test_malformed_and_duplicate_targets_fail_before_output(self):
        for value in ('missing-separator', '=file', 'unsupported=' + str(self.path)):
            with self.subTest(value=value), self.assertRaises(ValueError):
                self.load([value])
        with self.assertRaises(ValueError):
            self.load([self.target + '=' + str(self.path)] * 2)
        self.path.write_text('{')
        with self.assertRaises(ValueError):
            self.load()

    def test_source_binding_refuses_unknown_changed_or_disagreeing_sources(self):
        baseline = copy.deepcopy(self.evidence)
        for change in ('bad-source', 'unknown-source', 'artifact-source'):
            self.evidence = copy.deepcopy(baseline)
            if change == 'bad-source': self.evidence['sourceCommit'] = 'not-a-commit'
            if change == 'unknown-source': self.evidence['sourceCommit'] = 'f' * 40
            if change == 'artifact-source': self.evidence['artifacts']['system-helper']['sourceCommit'] = 'e' * 40
            self.save()
            with self.subTest(change=change), self.assertRaises(ValueError): self.load()
        self.evidence = baseline
        self.save()
        (self.repo / 'compiled.rs').write_text('changed compiled input\n')
        self.git('add', '.')
        self.git('commit', '-qm', 'change binary input')
        with self.assertRaisesRegex(ValueError, 'source inputs'): self.load()

    def test_known_release_tooling_keeps_the_frozen_cli_source(self):
        for name in ('scripts/native-local-darwin-build.py', 'scripts/release_production_tests.py',
                     '.github/workflows/release-tracks.yml', 'docs/release-tracks.md', 'AGENTS.md'):
            path = self.repo / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text('noncompiled release tooling\n')
        self.git('add', '.')
        self.git('commit', '-qm', 'release tooling only')
        self.assertEqual(self.load()[self.target]['sourceCommit'], self.source)

    def test_packaging_only_ancestor_preserves_source_and_unrelated_docs_do_not_get_waived(self):
        path = self.repo / 'scripts/package-distribution.py'
        path.parent.mkdir()
        path.write_text('packaging-only edit\n')
        self.git('add', '.')
        self.git('commit', '-qm', 'package producer')
        loaded = self.load()
        self.assertEqual(loaded[self.target]['sourceCommit'], self.source)
        path = self.repo / 'docs/embedded-resource.md'
        path.parent.mkdir()
        path.write_text('unknown input\n')
        self.git('add', '.')
        self.git('commit', '-qm', 'unrecognized input')
        with self.assertRaisesRegex(ValueError, 'source inputs'): self.load()

    def test_identity_lengths_member_hash_and_platform_must_match(self):
        baseline = copy.deepcopy(self.evidence)
        for field, value in [('sha256', '0' * 64), ('bytes', True), ('platform', 'linux/amd64')]:
            self.evidence = copy.deepcopy(baseline)
            self.evidence['artifacts']['system-helper'][field] = value
            self.save()
            with self.subTest(field=field), self.assertRaises(ValueError): self.load()
        self.evidence = copy.deepcopy(baseline)
        self.evidence['artifacts']['system-helper']['members']['bin/system']['sha256'] = '0' * 64
        self.save()
        with self.assertRaises(ValueError): self.load()

    def test_wrong_architecture_missing_members_and_nonexecutables_fail(self):
        original = self.members.copy()
        changed = bytearray(self.members['bin/system'])
        changed[18:20] = struct.pack('<H', 62)
        self.members['bin/system'] = bytes(changed)
        self.write_archive()
        with self.assertRaises(ValueError): self.load()
        self.members = original.copy()
        del self.members['bin/system']
        self.write_archive()
        with self.assertRaises(ValueError): self.load()
        self.members = original
        self.write_archive(mode=0o644)
        with self.assertRaises(ValueError): self.load()

    def test_all_advertised_target_headers_are_verified(self):
        for target, (platform, kind, machine) in PACKAGE.CLI_TARGETS.items():
            for name in self.members:
                data = bytearray(32)
                if kind == 'elf':
                    data[:6] = b'\x7fELF\x02\x01'
                    data[18:20] = struct.pack('<H', machine)
                else:
                    data[:4] = b'\xcf\xfa\xed\xfe'
                    data[4:8] = struct.pack('<I', machine)
                    data[12:16] = struct.pack('<I', 2)
                self.members[name] = bytes(data)
            self.write_archive()
            self.evidence['artifacts']['system-helper']['platform'] = platform
            self.save()
            with self.subTest(target=target):
                loaded = self.load([target + '=' + str(self.path)])
                self.assertEqual(loaded[target]['artifact']['platform'], platform)

    def test_unsafe_extra_duplicate_and_link_members_fail(self):
        for name, kind in [('bin/../escape', tarfile.REGTYPE), ('/absolute', tarfile.REGTYPE),
                           ('bin/system', tarfile.REGTYPE), ('bin/link', tarfile.SYMTYPE),
                           ('extra', tarfile.REGTYPE), ('bin/hard', tarfile.LNKTYPE)]:
            member = tarfile.TarInfo(name)
            data = self.members.get(name, b'x')
            member.type, member.size, member.linkname = kind, len(data) if kind == tarfile.REGTYPE else 0, 'bin/system'
            member.mode = 0o755
            self.write_archive(extra=member, extra_data=data)
            with self.subTest(name=name, kind=kind), self.assertRaises(ValueError): self.load()

    def test_source_and_archive_symlinks_and_conflicting_outputs_fail(self):
        link = self.root / 'evidence-link.json'
        link.symlink_to(self.path)
        with self.assertRaises(ValueError): self.load([self.target + '=' + str(link)])
        archive = self.root / 'helper.tar.gz'
        archived = self.root / 'real.tar.gz'
        archive.rename(archived)
        archive.symlink_to(archived)
        with self.assertRaises(ValueError): self.load()
        archive.unlink()
        archived.rename(archive)
        out = self.root / 'out'; out.mkdir()
        asset = out / ('system-0.1.3-' + self.target + '.tar.gz')
        asset.write_bytes(b'retained catalog default')
        PACKAGE.apply_cli_overrides({}, self.load(), out, '0.1.3')
        self.assertEqual(asset.read_bytes(), archive.read_bytes())
        provenance = out / ('system-0.1.3-' + self.target + '-cli-provenance.json')
        asset.unlink()
        asset.symlink_to(archive)
        with self.assertRaises(ValueError): PACKAGE.apply_cli_overrides({}, self.load(), out, '0.1.3')
        asset.unlink()
        provenance.unlink()
        provenance.symlink_to(self.path)
        with self.assertRaises(ValueError): PACKAGE.apply_cli_overrides({}, self.load(), out, '0.1.3')
        provenance.unlink()
        provenance.write_text('conflicting provenance')
        with self.assertRaises(ValueError): PACKAGE.apply_cli_overrides({}, self.load(), out, '0.1.3')


class ArchiveCowTests(unittest.TestCase):
    """Small private fixtures only; real Darwin clone controls never byte-copy."""

    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix='system-archive-cow-')
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.source = self.root / 'source.tar.gz'
        self.payload = bytes(range(256)) * 1024  # 256 KiB, below the 1-MiB source cap.
        self.source.write_bytes(self.payload)
        self.source.chmod(0o640)
        self.addCleanup(self.assert_fixture_cap)

    def assert_fixture_cap(self):
        size = sum(path.stat().st_size for path in self.root.rglob('*')
                   if path.is_file() and not path.is_symlink())
        self.assertLessEqual(size, 16 * 1024 * 1024)

    def assert_independent_identity(self, destination):
        source, copied = self.source.stat(), destination.stat()
        self.assertEqual(destination.read_bytes(), self.payload)
        self.assertEqual(source.st_dev, copied.st_dev)
        self.assertNotEqual(source.st_ino, copied.st_ino)
        self.assertEqual(source.st_nlink, 1)
        self.assertEqual(copied.st_nlink, 1)

    @unittest.skipUnless(sys.platform == 'darwin', 'real clonefile requires Darwin/APFS')
    def test_real_native_clone_has_distinct_identity_and_mutation_isolation(self):
        destination = self.root / 'native.tar.gz'
        native = PACKAGE._clone_archive
        with mock.patch.object(PACKAGE, '_clone_archive', wraps=native) as cloned, \
                mock.patch.object(PACKAGE.shutil, 'copyfile', side_effect=AssertionError('ordinary byte copy forbidden')):
            PACKAGE.copy_archive(self.source, destination)
        cloned.assert_called_once()
        self.assertEqual(Path(cloned.call_args.args[0]), self.source)
        self.assert_independent_identity(destination)
        self.assertEqual(stat.S_IMODE(destination.stat().st_mode), 0o640)
        destination.write_bytes(b'destination changed')
        self.assertEqual(self.source.read_bytes(), self.payload)
        self.source.write_bytes(b'source changed')
        self.assertEqual(destination.read_bytes(), b'destination changed')

    @unittest.skipUnless(sys.platform == 'darwin', 'real archive assembly clone requires Darwin/APFS')
    def test_actual_native_catalog_assembly_succeeds_with_ordinary_byte_copy_forbidden(self):
        # Unlike an interface-only RED, the current real assembler reaches
        # shutil.copy -> copyfile here and must fail the forbidden-copy control.
        with tarfile.open(self.source, 'w:gz') as archive:
            member = tarfile.TarInfo('studio/fixture.txt')
            member.size = len(b'qualified native archive\n')
            archive.addfile(member, io.BytesIO(b'qualified native archive\n'))
        self.payload = self.source.read_bytes()
        digest = hashlib.sha256(self.payload).hexdigest()
        catalog = self.root / 'catalog.json'
        catalog.write_text(json.dumps({'schemaVersion': 1, 'completeSystem': True, 'profile': {
            'artifacts': {'studio': {'archive': self.source.name, 'sha256': digest,
                'bytes': len(self.payload), 'sourceCommit': 'a' * 40,
                'platform': {'os': 'darwin', 'architecture': 'arm64'}}}}}))
        out = self.root / 'out'
        out.mkdir()
        with mock.patch.object(PACKAGE.shutil, 'copyfile', side_effect=AssertionError('ordinary byte copy forbidden')):
            catalogs, clis = PACKAGE.package_native_catalogs(['local=' + str(catalog)], out, '0.1.4')
        self.assertEqual(clis, {})
        packaged = json.loads((out / catalogs['local/darwin-arm64']['asset']).read_text())
        destination = out / packaged['profile']['artifacts']['studio']['archive']
        self.assert_independent_identity(destination)
        self.assertEqual(packaged['profile']['artifacts']['studio']['sha256'], digest)
        self.assertEqual(packaged['profile']['artifacts']['studio']['bytes'], len(self.payload))

    @unittest.skipUnless(sys.platform == 'darwin', 'real immutable archive requires Darwin')
    def test_readonly_archives_clone_without_changing_input_mode_or_attributes(self):
        attribute = 'com.hamster.archive-readonly'
        subprocess.run(['/usr/bin/xattr', '-w', attribute, 'retain', str(self.source)], check=True)
        self.source.chmod(0o444)
        baseline = self.root / 'ordinary-mode'
        shutil.copyfile(self.source, baseline)
        for preserve_mode in (True, False):
            destination = self.root / ('readonly-' + str(preserve_mode))
            with mock.patch.object(PACKAGE.shutil, 'copyfile', side_effect=AssertionError('ordinary byte copy forbidden')):
                PACKAGE.copy_archive(self.source, destination, preserve_mode=preserve_mode)
            self.assert_independent_identity(destination)
            self.assertEqual(stat.S_IMODE(destination.stat().st_mode),
                             0o444 if preserve_mode else stat.S_IMODE(baseline.stat().st_mode))
            self.assertEqual(stat.S_IMODE(self.source.stat().st_mode), 0o444)
            self.assertEqual(subprocess.check_output(['/usr/bin/xattr', '-p', attribute, str(self.source)]), b'retain\n')

    def test_non_darwin_uses_the_existing_ordinary_copy_semantics(self):
        byte_copy = shutil.copyfile
        with mock.patch('sys.platform', 'linux'), \
                mock.patch.object(PACKAGE, '_clone_archive', create=True, side_effect=AssertionError('must not clone')) as cloned, \
                mock.patch.object(PACKAGE.shutil, 'copyfile', wraps=byte_copy) as copied:
            PACKAGE.copy_archive(self.source, self.root / 'portable.tar.gz')
            PACKAGE.copy_archive(self.source, self.root / 'portable-content.tar.gz', preserve_mode=False)
        cloned.assert_not_called()
        self.assertEqual(copied.call_count, 2)
        self.assertEqual((self.root / 'portable.tar.gz').read_bytes(), self.payload)
        self.assertEqual(stat.S_IMODE((self.root / 'portable.tar.gz').stat().st_mode), 0o640)

    def test_unsupported_clone_filesystem_falls_back_without_changing_the_source(self):
        byte_copy = shutil.copyfile
        original = self.source.stat()
        destination = self.root / 'unsupported.tar.gz'
        with mock.patch('sys.platform', 'darwin'), \
                mock.patch.object(PACKAGE, '_clone_archive', create=True, side_effect=OSError(errno.ENOTSUP, 'fixture unsupported')) as cloned, \
                mock.patch.object(PACKAGE.shutil, 'copyfile', wraps=byte_copy) as copied:
            PACKAGE.copy_archive(self.source, destination)
        cloned.assert_called_once()
        copied.assert_called_once()
        self.assert_independent_identity(destination)
        self.assertEqual(self.source.stat().st_ino, original.st_ino)
        self.assertEqual(self.source.read_bytes(), self.payload)

    def test_existing_destination_is_replaced_with_the_original_permission_contract(self):
        for preserve_mode in (True, False):
            with self.subTest(preserve_mode=preserve_mode):
                destination = self.root / ('existing-' + str(preserve_mode))
                destination.write_bytes(b'old destination')
                destination.chmod(0o604)
                PACKAGE.copy_archive(self.source, destination, preserve_mode=preserve_mode)
                self.assertEqual(destination.read_bytes(), self.payload)
                self.assertEqual(stat.S_IMODE(destination.stat().st_mode), 0o640 if preserve_mode else 0o604)
                self.assertEqual(self.source.read_bytes(), self.payload)

    def test_destination_created_during_clone_admission_keeps_original_overwrite_semantics(self):
        destination = self.root / 'raced.tar.gz'
        identity = []

        def appeared(source, target):
            destination.write_bytes(b'new concurrent destination')
            destination.chmod(0o604)
            identity.append(destination.stat().st_ino)
            raise FileExistsError(errno.EEXIST, 'destination appeared')

        with mock.patch('sys.platform', 'darwin'), \
                mock.patch.object(PACKAGE, '_clone_archive', side_effect=appeared):
            PACKAGE.copy_archive(self.source, destination, preserve_mode=False)
        self.assertEqual(destination.read_bytes(), self.payload)
        self.assertEqual(destination.stat().st_ino, identity[0])
        self.assertEqual(stat.S_IMODE(destination.stat().st_mode), 0o604)
        self.assertEqual(self.source.read_bytes(), self.payload)

    def test_same_path_and_hardlink_alias_still_raise_same_file_errors(self):
        alias = self.root / 'same-inode.tar.gz'
        os.link(self.source, alias)
        for destination in (self.source, alias):
            for preserve_mode in (True, False):
                with self.subTest(destination=destination, preserve_mode=preserve_mode), \
                        self.assertRaises(shutil.SameFileError):
                    PACKAGE.copy_archive(self.source, destination, preserve_mode=preserve_mode)
        self.assertEqual(self.source.read_bytes(), self.payload)

    def test_source_and_destination_symlinks_keep_ordinary_following_behavior(self):
        source_link = self.root / 'source-link.tar.gz'
        source_link.symlink_to(self.source)
        target = self.root / 'destination-target.tar.gz'
        target.write_bytes(b'old target')
        destination_link = self.root / 'destination-link.tar.gz'
        destination_link.symlink_to(target)
        with mock.patch.object(PACKAGE, '_clone_archive', create=True, side_effect=AssertionError('symlinks require ordinary fallback')) as cloned:
            PACKAGE.copy_archive(source_link, self.root / 'from-link.tar.gz')
            PACKAGE.copy_archive(self.source, destination_link)
        cloned.assert_not_called()
        self.assertTrue(source_link.is_symlink())
        self.assertTrue(destination_link.is_symlink())
        self.assertEqual(source_link.readlink(), self.source)
        self.assertEqual(destination_link.readlink(), target)
        self.assertEqual((self.root / 'from-link.tar.gz').read_bytes(), self.payload)
        self.assertEqual(target.read_bytes(), self.payload)
        self.assertEqual(self.source.read_bytes(), self.payload)

    def test_preserve_mode_false_uses_new_file_creation_permissions_not_source_mode(self):
        self.source.chmod(0o600)
        prior = os.umask(0o027)
        try:
            PACKAGE.copy_archive(self.source, self.root / 'mode-preserved.tar.gz')
            PACKAGE.copy_archive(self.source, self.root / 'mode-content-only.tar.gz', preserve_mode=False)
        finally:
            os.umask(prior)
        self.assertEqual(stat.S_IMODE((self.root / 'mode-preserved.tar.gz').stat().st_mode), 0o600)
        self.assertEqual(stat.S_IMODE((self.root / 'mode-content-only.tar.gz').stat().st_mode), 0o640)
        self.assertEqual(stat.S_IMODE(self.source.stat().st_mode), 0o600)

    def test_copy_failure_propagates_without_mutating_the_source(self):
        destination = self.root / 'failed.tar.gz'
        original = self.source.stat()
        with mock.patch('sys.platform', 'darwin'), \
                mock.patch.object(PACKAGE, '_clone_archive', create=True, side_effect=OSError(errno.ENOTSUP, 'fixture unsupported')), \
                mock.patch.object(PACKAGE.shutil, 'copyfile', side_effect=PermissionError('fixture denied')):
            with self.assertRaisesRegex(PermissionError, 'fixture denied'):
                PACKAGE.copy_archive(self.source, destination)
        self.assertEqual(self.source.read_bytes(), self.payload)
        self.assertEqual(self.source.stat().st_ino, original.st_ino)
        self.assertEqual(stat.S_IMODE(self.source.stat().st_mode), 0o640)
        self.assertFalse(destination.exists())

    def test_destination_nul_is_rejected_before_native_path_conversion(self):
        destination = str(self.root / 'truncated.tar.gz') + '\0ignored'
        with mock.patch('sys.platform', 'darwin'), \
                mock.patch.object(PACKAGE, '_clone_archive', create=True) as cloned:
            with self.assertRaises(ValueError):
                PACKAGE.copy_archive(self.source, destination)
        cloned.assert_not_called()
        self.assertFalse((self.root / 'truncated.tar.gz').exists())
        self.assertEqual(self.source.read_bytes(), self.payload)

    def test_source_flags_use_ordinary_copy_without_changing_kernel_flags(self):
        actual_lstat = Path.lstat
        source_stat = actual_lstat(self.source)
        fields = {name: getattr(source_stat, name) for name in dir(source_stat)
                  if name.startswith('st_')}
        flagged = SimpleNamespace(**dict(fields, st_flags=getattr(stat, 'UF_NODUMP', 1)))
        byte_copy = shutil.copyfile

        def lstat(path, *args, **kwargs):
            return flagged if path == self.source else actual_lstat(path, *args, **kwargs)

        destination = self.root / 'flags-fallback.tar.gz'
        with mock.patch('sys.platform', 'darwin'), \
                mock.patch.object(Path, 'lstat', lstat), \
                mock.patch.object(PACKAGE, '_clone_archive', create=True) as cloned, \
                mock.patch.object(PACKAGE.shutil, 'copyfile', wraps=byte_copy) as copied:
            PACKAGE.copy_archive(self.source, destination)
        cloned.assert_not_called()
        copied.assert_called_once()
        self.assert_independent_identity(destination)
        self.assertEqual(getattr(self.source.stat(), 'st_flags', 0), getattr(source_stat, 'st_flags', 0))

    @unittest.skipUnless(sys.platform == 'darwin', 'real clone metadata requires Darwin')
    def test_source_extended_attributes_are_not_transferred_to_the_new_clone(self):
        attributes = ['com.hamster.archive-fixture', 'com.apple.ResourceFork']
        for attribute in attributes:
            subprocess.run(['/usr/bin/xattr', '-w', attribute, 'fixture', str(self.source)], check=True)
        native = PACKAGE._clone_archive
        destination = self.root / 'xattrs-cloned.tar.gz'
        with mock.patch.object(PACKAGE, '_clone_archive', wraps=native) as cloned, \
                mock.patch.object(PACKAGE.shutil, 'copyfile', side_effect=AssertionError('ordinary byte copy forbidden')):
            PACKAGE.copy_archive(self.source, destination)
        cloned.assert_called_once()
        self.assert_independent_identity(destination)
        for attribute in attributes:
            self.assertEqual(subprocess.check_output(['/usr/bin/xattr', '-p', attribute, str(self.source)]), b'fixture\n')
            absent = subprocess.run(['/usr/bin/xattr', '-p', attribute, str(destination)], capture_output=True)
            self.assertNotEqual(absent.returncode, 0)
        # OS-managed provenance may exist on either new file. Custom source
        # attributes must be absent, just as with the original data-only copy.
        ordinary = self.root / 'ordinary.tar.gz'
        shutil.copy(self.source, ordinary)
        for attribute in attributes:
            self.assertNotEqual(subprocess.run(['/usr/bin/xattr', '-p', attribute, str(ordinary)],
                                               capture_output=True).returncode, 0)

    @unittest.skipUnless(sys.platform == 'darwin', 'real exclusive clone errors require Darwin')
    def test_native_clone_exclusive_and_nul_errors_leave_both_inputs_unchanged(self):
        destination = self.root / 'existing-native.tar.gz'
        destination.write_bytes(b'old destination')
        with self.assertRaises(OSError) as error:
            PACKAGE._clone_archive(self.source, destination)
        self.assertEqual(error.exception.errno, errno.EEXIST)
        self.assertEqual(destination.read_bytes(), b'old destination')
        with self.assertRaises(ValueError):
            PACKAGE._clone_archive(self.source, str(self.root / 'nul') + '\0ignored')
        self.assertFalse((self.root / 'nul').exists())
        self.assertEqual(self.source.read_bytes(), self.payload)

    @unittest.skipUnless(sys.platform == 'darwin', 'real new clone failure control requires Darwin')
    def test_metadata_normalization_failure_propagates_without_byte_copy_retry(self):
        destination = self.root / 'metadata-failed.tar.gz'
        with mock.patch.object(PACKAGE.subprocess, 'run', side_effect=subprocess.CalledProcessError(1, ['xattr'])) as command, \
                mock.patch.object(PACKAGE.shutil, 'copyfile', side_effect=AssertionError('must not retry after metadata failure')):
            with self.assertRaises(subprocess.CalledProcessError):
                PACKAGE.copy_archive(self.source, destination)
        self.assertEqual(command.call_args.args[0][0:2], ['/usr/bin/xattr', '-cs'])
        self.assertTrue(command.call_args.args[0][2].startswith('/dev/fd/'))
        self.assertEqual(command.call_args.kwargs['pass_fds'], (int(command.call_args.args[0][2].rsplit('/', 1)[1]),))
        self.assertTrue(command.call_args.kwargs['check'])
        self.assertNotIn('shell', command.call_args.kwargs)
        self.assert_independent_identity(destination)

    @unittest.skipUnless(sys.platform == 'darwin', 'real no-follow metadata control requires Darwin')
    def test_replacement_symlink_during_normalization_never_mutates_source(self):
        attribute = 'com.hamster.archive-source-guard'
        subprocess.run(['/usr/bin/xattr', '-w', attribute, 'retain', str(self.source)], check=True)
        destination = self.root / 'swapped.tar.gz'
        real_run = subprocess.run
        observed = []

        def swapped(command, **kwargs):
            observed.append(command)
            destination.unlink()
            destination.symlink_to(self.source)
            return real_run(command, **kwargs)

        with mock.patch.object(PACKAGE.subprocess, 'run', side_effect=swapped):
            with self.assertRaises((ValueError, subprocess.CalledProcessError)):
                PACKAGE.copy_archive(self.source, destination, preserve_mode=False)
        self.assertTrue(destination.is_symlink())
        self.assertEqual(observed[0][0:2], ['/usr/bin/xattr', '-cs'])
        self.assertEqual(subprocess.check_output(['/usr/bin/xattr', '-p', attribute, str(self.source)]), b'retain\n')
        self.assertEqual(self.source.read_bytes(), self.payload)
        self.assertEqual(stat.S_IMODE(self.source.stat().st_mode), 0o640)

    @unittest.skipUnless(sys.platform == 'darwin', 'real pinned metadata control requires Darwin')
    def test_replacement_hardlink_during_normalization_never_mutates_source(self):
        attribute = 'com.hamster.archive-hardlink-guard'
        subprocess.run(['/usr/bin/xattr', '-w', attribute, 'retain', str(self.source)], check=True)
        destination = self.root / 'hardlink-swapped.tar.gz'
        real_run = subprocess.run

        def swapped(command, **kwargs):
            destination.unlink()
            os.link(self.source, destination)
            return real_run(command, **kwargs)

        with mock.patch.object(PACKAGE.subprocess, 'run', side_effect=swapped):
            with self.assertRaises(ValueError):
                PACKAGE.copy_archive(self.source, destination, preserve_mode=False)
        retained = subprocess.run(['/usr/bin/xattr', '-p', attribute, str(self.source)], capture_output=True)
        self.assertEqual(retained.returncode, 0, 'source xattr survives a replacement hardlink')
        self.assertEqual(retained.stdout, b'retain\n')
        self.assertEqual(self.source.read_bytes(), self.payload)
        self.assertEqual(stat.S_IMODE(self.source.stat().st_mode), 0o640)

    @unittest.skipUnless(sys.platform == 'darwin', 'native ACL comparison requires Darwin')
    def test_source_acl_is_not_transferred_beyond_normal_destination_inheritance(self):
        user = subprocess.check_output(['/usr/bin/id', '-un'], text=True).strip()
        subprocess.run(['/bin/chmod', '+a', 'user:' + user + ' allow read', str(self.source)], check=True)
        ordinary, destination = self.root / 'acl-byte-copy', self.root / 'acl-clone'
        shutil.copy(self.source, ordinary)
        PACKAGE.copy_archive(self.source, destination)

        def acl_rows(path):
            return [line.strip() for line in subprocess.check_output(['/bin/ls', '-lde', str(path)], text=True).splitlines()[1:]]

        self.assertTrue(acl_rows(self.source), 'fixture actually carries a source ACL')
        self.assertEqual(acl_rows(destination), acl_rows(ordinary))
        self.assert_independent_identity(destination)

    def test_creation_mode_probe_failure_falls_back_to_original_copyfile(self):
        destination = self.root / 'mode-probe-fallback.tar.gz'
        with mock.patch('sys.platform', 'darwin'), \
                mock.patch.object(PACKAGE.tempfile, 'TemporaryDirectory', side_effect=PermissionError('private probe unavailable')), \
                mock.patch.object(PACKAGE, '_clone_archive', side_effect=AssertionError('probe failed before clone')) as cloned:
            PACKAGE.copy_archive(self.source, destination, preserve_mode=False)
        cloned.assert_not_called()
        self.assert_independent_identity(destination)

    @unittest.skipUnless(sys.platform == 'darwin', 'real clone mode failure requires Darwin')
    def test_mode_failure_propagates_without_mutating_source(self):
        destination = self.root / 'mode-failed.tar.gz'
        with mock.patch.object(PACKAGE.os, 'fchmod', side_effect=PermissionError('fixture mode denied')), \
                mock.patch.object(PACKAGE.shutil, 'copyfile', side_effect=AssertionError('must not retry mode failure')):
            with self.assertRaisesRegex(PermissionError, 'fixture mode denied'):
                PACKAGE.copy_archive(self.source, destination)
        self.assert_independent_identity(destination)



if __name__ == '__main__':
    unittest.main()
