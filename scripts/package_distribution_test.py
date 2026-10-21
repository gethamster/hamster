"""Archive/provenance regressions; no builds, executables, installs or credentials."""
import copy
import hashlib
import importlib.util
import io
import json
from pathlib import Path
import struct
import subprocess
import tarfile
import tempfile
import unittest

SPEC = importlib.util.spec_from_file_location('package_distribution', Path(__file__).with_name('package-distribution.py'))
PACKAGE = importlib.util.module_from_spec(SPEC)
# The packaging module must be importable without building or parsing CLI arguments.
SPEC.loader.exec_module(PACKAGE)


class CliArchiveTests(unittest.TestCase):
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
        for name in ('system', 'system-worker', 'system-admission'):
            data = bytearray(32)
            data[:6] = b'\x7fELF\x02\x01'
            data[18:20] = struct.pack('<H', 183)
            self.members['bin/' + name] = bytes(data) + name.encode()
        self.write_archive()

    def git(self, *args):
        return subprocess.check_output(['git', '-C', str(self.repo), *args], text=True).strip()

    def write_archive(self, extra=None, mode=0o755, extra_data=b'x'):
        archive = self.root / 'helper.tar.gz'
        with tarfile.open(archive, 'w:gz') as tar:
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
        del self.members['bin/system-worker']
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


if __name__ == '__main__':
    unittest.main()
