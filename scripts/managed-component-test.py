#!/usr/bin/env python3
import copy
import hashlib
import importlib.util
import json
from pathlib import Path
import tempfile
import subprocess
import tarfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location('managed_component', Path(__file__).with_name('managed-component.py'))
managed = importlib.util.module_from_spec(spec)
spec.loader.exec_module(managed)


class ManagedComponentTests(unittest.TestCase):
    def test_openshell_combines_both_archives_and_preserves_licenses(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            cli = root / 'cli'
            gateway = root / 'gateway'
            for directory, name in ((cli, 'openshell'), (gateway, 'openshell-gateway')):
                (directory / 'bin').mkdir(parents=True)
                (directory / 'bin' / name).write_bytes(name.encode())
                (directory / 'LICENSE').write_text('license')
                (directory / 'LICENSE-UPSTREAM').write_text('upstream license')
            archive = root / 'gateway.tar.gz'
            def pack_gateway():
                with tarfile.open(archive, 'w:gz') as bundle:
                    for path in sorted(gateway.rglob('*')):
                        if path.is_file():
                            bundle.add(path, arcname=path.relative_to(gateway))
            pack_gateway()
            managed.normalize_openshell(cli, archive)
            self.assertEqual((cli / 'bin/openshell-gateway').read_bytes(), b'openshell-gateway')
            self.assertEqual((cli / 'LICENSE-UPSTREAM').read_text(), 'upstream license')
            (cli / 'bin/openshell-gateway').unlink()
            (gateway / 'LICENSE').write_text('different license')
            pack_gateway()
            with self.assertRaisesRegex(ValueError, 'licenses differ'):
                managed.normalize_openshell(cli, archive)

    def test_openshell_places_its_compute_drivers_beside_the_gateway(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            def archive(name):
                directory = root / name
                (directory / 'bin').mkdir(parents=True)
                (directory / 'bin' / name).write_bytes(name.encode())
                (directory / 'LICENSE').write_text('license')
                (directory / 'LICENSE-UPSTREAM').write_text('upstream license')
                path = root / (name + '.tar.gz')
                with tarfile.open(path, 'w:gz') as bundle:
                    for item in sorted(directory.rglob('*')):
                        if item.is_file():
                            bundle.add(item, arcname=item.relative_to(directory))
                return path
            cli = root / 'payload'
            (cli / 'bin').mkdir(parents=True)
            (cli / 'bin/openshell').write_bytes(b'openshell')
            (cli / 'LICENSE').write_text('license')
            (cli / 'LICENSE-UPSTREAM').write_text('upstream license')
            drivers = [(name, archive(name)) for name in managed.OPENSHELL_DRIVERS['linux/amd64']]
            managed.normalize_openshell(cli, archive('openshell-gateway'), drivers)
            for name in ('openshell-gateway', 'openshell-driver-docker', 'openshell-driver-podman'):
                self.assertEqual((cli / 'bin' / name).read_bytes(), name.encode())
            self.assertEqual(managed.OPENSHELL_DRIVERS['darwin/arm64'], ('openshell-driver-docker',))
            self.assertEqual(managed.openshell_archive('openshell-x86_64-unknown-linux-musl.tar.gz',
                                                       'openshell-driver-podman', 'linux/amd64'),
                             'openshell-driver-podman-x86_64-unknown-linux-gnu.tar.gz')
            self.assertEqual(managed.openshell_archive('openshell-aarch64-apple-darwin.tar.gz',
                                                       'openshell-driver-docker', 'darwin/arm64'),
                             'openshell-driver-docker-aarch64-apple-darwin.tar.gz')

    def test_assembly_reuses_earlier_agent_and_current_identity_helpers(self):
        spec = importlib.util.spec_from_file_location('managed_assembly', Path(__file__).with_name('managed-assembly.py'))
        assembly = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(assembly)
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary).resolve()
            source = directory / 'source'
            source.mkdir()
            def git(*args):
                return subprocess.check_output(['git', '-C', str(source), *args], text=True).strip()
            git('init', '-q')
            (source / 'version').write_text('accepted Agent')
            git('add', '.')
            git('-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid', 'commit', '-qm', 'agent')
            agent = git('rev-parse', 'HEAD')
            (source / 'version').write_text('current runtime helpers')
            git('add', '.')
            git('-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid', 'commit', '-qm', 'runtime')
            current = git('rev-parse', 'HEAD')
            sources = directory / 'sources'
            sources.mkdir()
            git('bundle', 'create', str(sources / 'source.bundle'), 'HEAD')
            inputs = directory / 'inputs'
            for name in ('agent', 'zitadel'):
                (inputs / name).mkdir(parents=True)
                (inputs / name / 'receipt.json').write_text('{}')
            selection = {'platform': 'darwin/arm64', 'system_commit': current, 'components': {
                'agent': {'input': 'agent', 'artifact': 'agent.tar.gz', 'source_commit': agent},
                'zitadel': {'input': 'zitadel', 'artifact': 'identity.tar.gz', 'source_commit': 'a' * 40}}}
            selected = []
            def import_component(plan, name, _receipt, _sha, _artifacts, _artifact, output, *, system_source, identity_version):
                revision = subprocess.check_output(['git', '-C', str(system_source), 'rev-parse', 'HEAD'], text=True).strip()
                selected.append((name, revision))
                output.mkdir()
                output.with_suffix('.provenance.json').write_text('{}')
            identity = {'commit_sha': current, 'tree_sha': git('rev-parse', 'HEAD^{tree}')}
            with patch.object(assembly.managed, 'import_component', side_effect=import_component):
                assembly.prepare(inputs, sources, identity, selection, directory / 'output')
            self.assertEqual(selected, [('agent', agent), ('zitadel', current)])

    def test_identity_reuses_binary_and_binds_runtime_helpers_to_system_source(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary).resolve()
            source = directory / 'system'
            helpers = source / 'apps/studio/deploy/identity'
            helpers.mkdir(parents=True)
            for name in ('run.py', 'authorization.py'):
                (helpers / name).write_text('# reviewed ' + name)
            (helpers / 'run.py').write_text('REVISION = "' + 'b' * 40 + '"\n')
            def git(*args):
                return subprocess.check_output(['git', '-C', str(source), *args], text=True).strip()
            git('init', '-q')
            git('-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid', 'add', '.')
            git('-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid', 'commit', '-qm', 'runtime')
            root = directory / 'payload'
            (root / 'bin').mkdir(parents=True)
            binary = b'compiled identity'
            (root / 'bin/zitadel').write_bytes(binary)
            (root / 'LICENSE').write_text('license')
            archive = directory / 'zitadel.tar.gz'
            archive.write_bytes(b'retained archive')
            plan = {'systemCommit': git('rev-parse', 'HEAD'),
                    'platform': {'os': 'darwin', 'architecture': 'arm64'},
                    'components': {'zitadel': {'sourceCommit': 'a' * 40}}}
            metadata = {'schema_version': 1, 'component': 'zitadel', 'loopbackOnly': True,
                        'platform': 'darwin/arm64', 'archive': archive.name,
                        'sha256': managed.producer.sha(archive), 'bytes': archive.stat().st_size}
            inputs = []
            managed.identity_runtime(plan, root, metadata, archive, source, '4.20.0-system.3', inputs)
            self.assertEqual((root / 'bin/zitadel').read_bytes(), binary)
            identity = json.loads((root / 'identity-build.json').read_text())
            self.assertEqual(identity['binarySha256'], managed.producer.sha(root / 'bin/zitadel'))
            self.assertEqual(identity['upstreamCommit'], 'a' * 40)
            self.assertEqual({row['sourceCommit'] for row in inputs}, {plan['systemCommit']})
            # The launcher is the reviewed file as it is; the build it serves is pinned beside it.
            self.assertEqual((root / 'bin/run.py').read_text(), (helpers / 'run.py').read_text())
            self.assertEqual(json.loads((root / 'bin/identity-pin.json').read_text()),
                             {'version': '4.20.0-system.3', 'revision': 'a' * 40})
            modern = directory / 'modern-payload'
            (modern / 'bin').mkdir(parents=True)
            (modern / 'bin/zitadel').write_bytes(binary)
            (modern / 'LICENSE').write_text('license')
            modern_metadata = {**metadata, 'version': '4.21.0-system.1', 'sourceCommit': 'a' * 40,
                               'sourceTree': 'c' * 40, 'sharedPort': True,
                               'listenerPatchSha256': 'd' * 64, 'sharedPortPatchSha256': 'e' * 64}
            managed.identity_runtime(plan, modern, modern_metadata, archive, source, None, [],
                                     source_identity={'commit_sha': 'a' * 40, 'tree_sha': 'c' * 40})
            modern_receipt = json.loads((modern / 'identity-build.json').read_text())
            self.assertEqual(modern_receipt['version'], '4.21.0-system.1')
            self.assertEqual(modern_receipt['sourceTree'], 'c' * 40)
            self.assertTrue(modern_receipt['sharedPort'])
            self.assertEqual(json.loads((modern / 'bin/identity-pin.json').read_text()),
                             {'version': '4.21.0-system.1', 'revision': 'a' * 40})
            for changed in ({'sourceTree': 'f' * 40}, {'sourceCommit': 'f' * 40},
                            {'sharedPort': False}, {'listenerPatchSha256': 'invalid'}):
                with self.assertRaisesRegex(ValueError, 'verified build source'):
                    managed.identity_runtime(plan, modern, {**modern_metadata, **changed}, archive, source, None, [],
                                             source_identity={'commit_sha': 'a' * 40, 'tree_sha': 'c' * 40})
            with self.assertRaisesRegex(ValueError, 'verified build source'):
                managed.identity_runtime(plan, modern, modern_metadata, archive, source, '4.20.0-system.3', [],
                                         source_identity={'commit_sha': 'a' * 40, 'tree_sha': 'c' * 40})
            metadata['loopbackOnly'] = False
            with self.assertRaisesRegex(ValueError, 'owning build metadata'):
                managed.identity_runtime(plan, root, metadata, archive, source, '4.20.0-system.3', [])
            metadata['loopbackOnly'] = True
            (helpers / 'run.py').write_text('changed after review')
            with self.assertRaisesRegex(ValueError, 'accepted clean System source'):
                managed.identity_runtime(plan, root, metadata, archive, source, '4.20.0-system.3', [])

    def test_arm_receipts_check_actual_executable_architecture(self):
        headers = {
            'linux': b'\x7fELF\x02\x01' + b'\0' * 12 + b'\xb7\0',
            'darwin': b'\xcf\xfa\xed\xfe\x0c\0\0\x01' + b'\0' * 12,
        }
        for os_name, header in headers.items():
            with self.subTest(os=os_name), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                artifacts = root / 'artifacts'
                artifacts.mkdir()
                (artifacts / 'releases').write_bytes(header)
                (artifacts / 'LICENSE').write_text('license')
                plan = {'platform': {'os': os_name, 'architecture': 'arm64'},
                        'components': {'releases': {'sourceCommit': 'a' * 40}}}
                receipt = {'build': {'schema_version': 1, 'id': 'b' * 64, 'state': 'succeeded',
                           'source': {'commit_sha': 'a' * 40, 'tree_sha': 'c' * 40},
                           'configuration': {'platform': os_name + '/arm64', 'required_checks': ['test']}},
                           'result': {'outcome': {'status': 'succeeded', 'artifacts': [
                               {'name': p.name, 'sha256': managed.producer.sha(p), 'size': p.stat().st_size}
                               for p in artifacts.iterdir()],
                               'checks': [{'name': 'test', 'passed': True, 'evidence_sha256': 'd' * 64}]}}}
                path = root / 'receipt.json'
                path.write_text(json.dumps(receipt))
                managed.import_component(plan, 'releases', path, managed.producer.sha(path),
                                         artifacts, 'releases', root / 'output')
                actual = json.loads((root / 'output.provenance.json').read_text())
                self.assertEqual(actual['platform'], plan['platform'])
                self.assertEqual(actual['executables'], ['bin/releases'])
                if os_name == 'darwin':
                    registered = copy.deepcopy(receipt)
                    outcome = registered['result']['outcome']
                    for row in outcome['artifacts']:
                        row['sha384'] = hashlib.sha384((artifacts / row['name']).read_bytes()).hexdigest()
                    outcome['checks'][0]['evidence_sha384'] = 'e' * 96
                    def import_registered(target):
                        path.write_text(json.dumps(registered))
                        managed.import_component(plan, 'releases', path, hashlib.sha384(path.read_bytes()).hexdigest(),
                                                 artifacts, 'releases', root / target)
                    import_registered('registered')
                    dual = json.loads((root / 'registered.provenance.json').read_text())['inputs']
                    self.assertTrue(all('sha256' in item and 'sha384' in item for item in dual))
                    outcome['artifacts'][0]['sha384'] = '0' * 96
                    with self.assertRaisesRegex(ValueError, 'Retained artifact differs'):
                        import_registered('tampered')
                # A valid receipt for the other architecture cannot disguise its bytes.
                plan['platform']['os'] = 'darwin' if os_name == 'linux' else 'linux'
                receipt['build']['configuration']['platform'] = plan['platform']['os'] + '/arm64'
                path.write_text(json.dumps(receipt))
                with self.assertRaisesRegex(ValueError, 'foreign'):
                    managed.import_component(plan, 'releases', path, managed.producer.sha(path),
                                             artifacts, 'releases', root / 'foreign')

    def test_owning_adam_layout_preserves_dependency_licenses(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            package = root / 'adam-v0.1.30-aarch64-apple-darwin'
            package.mkdir()
            (package / 'adam').write_bytes(b'compiled once')
            (package / 'LICENSE').write_text('owner license')
            (package / 'licenses').mkdir()
            (package / 'licenses/dependency').write_text('dependency license')
            managed.normalize_adam(root, 'darwin/arm64')
            self.assertEqual((root / 'bin/adam').read_bytes(), b'compiled once')
            self.assertEqual((root / 'licenses/dependency').read_text(), 'dependency license')
            with self.assertRaises(ValueError):
                managed.normalize_adam(root, 'linux/arm64')

    def test_import_reuses_measured_binary_and_rejects_changed_bytes_or_receipts(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            artifacts = root / 'artifacts'
            artifacts.mkdir()
            binary = b'\x7fELF\x02\x01' + b'\0' * 12 + b'\x3e\0retained executable'
            (artifacts / 'releases').write_bytes(binary)
            (artifacts / 'LICENSE').write_text('retained license')
            rows = [{'name': path.name, 'sha256': managed.producer.sha(path), 'size': path.stat().st_size}
                    for path in sorted(artifacts.iterdir())]
            plan = {'platform': managed.producer.PLATFORM,
                    'components': {'releases': {'sourceCommit': 'a' * 40, 'acquisition': 'source'}}}
            receipt = {'build': {'schema_version': 1, 'id': 'b' * 64, 'state': 'succeeded',
                       'source': {'commit_sha': 'a' * 40, 'tree_sha': 'c' * 40},
                       'configuration': {'platform': 'linux/amd64', 'required_checks': ['test']}},
                       'result': {'outcome': {'status': 'succeeded', 'artifacts': rows,
                                  'checks': [{'name': 'test', 'passed': True, 'evidence_sha256': 'd' * 64}]}}}
            path = root / 'receipt.json'
            def apply(value, output):
                path.write_text(json.dumps(value))
                return managed.import_component(plan, 'releases', path, managed.producer.sha(path),
                                                artifacts, 'releases', root / output)
            apply(receipt, 'one')
            apply(receipt, 'two')
            self.assertEqual((root / 'one/bin/releases').read_bytes(), binary)
            self.assertEqual(managed.producer.inventory(root / 'one'), managed.producer.inventory(root / 'two'))
            provenance = json.loads((root / 'one.provenance.json').read_text())
            self.assertEqual(provenance['inputs'][0]['buildId'], 'b' * 64)
            self.assertEqual(provenance['sourceCommit'], 'a' * 40)
            for field, value in [('state', 'running'), ('schema_version', 2)]:
                changed = copy.deepcopy(receipt)
                changed['build'][field] = value
                with self.assertRaises(ValueError):
                    apply(changed, 'invalid')
            changed = copy.deepcopy(receipt)
            changed['result']['outcome']['checks'][0]['passed'] = False
            with self.assertRaises(ValueError):
                apply(changed, 'failed-check')
            path.write_text(json.dumps(receipt))
            with self.assertRaisesRegex(ValueError, 'receipt SHA256'):
                managed.import_component(plan, 'releases', path, 'e' * 64, artifacts, 'releases', root / 'changed-receipt')
            (artifacts / 'releases').write_bytes(binary + b'changed')
            with self.assertRaisesRegex(ValueError, 'Retained artifact differs'):
                apply(receipt, 'changed-artifact')


    def test_staging_under_a_setgid_directory_does_not_mark_the_payload_privileged(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary) / 'payload'
            (root / 'bin').mkdir(parents=True)
            (root / 'bin/tool').write_bytes(b'tool')
            for directory in (root, root / 'bin'):
                directory.chmod(0o2750)
            managed.clear_inherited_setgid(root)
            for directory in (root, root / 'bin'):
                self.assertFalse(directory.stat().st_mode & 0o7000, directory)
            self.assertEqual([path.name for path in managed.producer.files(root)], ['tool'])
            (root / 'bin/tool').chmod(0o4755)
            with self.assertRaisesRegex(ValueError, 'privileged mode bits'):
                managed.producer.files(root)

    def test_openshell_unpacked_into_a_setgid_staging_folder_normalizes(self):
        # Foundry stages points under a setgid folder: what unpack makes there carries setgid,
        # and OpenShell's normalization inventories the payload before it is finished.
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            def archive(name):
                directory = root / 'source' / name
                (directory / 'bin').mkdir(parents=True)
                (directory / 'bin' / name).write_bytes(name.encode())
                (directory / 'LICENSE').write_text('license')
                (directory / 'LICENSE-UPSTREAM').write_text('upstream license')
                path = root / (name + '.tar.gz')
                with tarfile.open(path, 'w:gz') as bundle:
                    for item in sorted(directory.rglob('*')):
                        bundle.add(item, arcname=item.relative_to(directory), recursive=False)
                return path
            staging = root / 'staging'
            staging.mkdir()
            staging.chmod(0o2750)
            payload = staging / 'payload'
            payload.mkdir()
            payload.chmod(0o2750)
            managed.unpack(archive('openshell'), payload)
            managed.normalize_openshell(payload, archive('openshell-gateway'),
                                        [('openshell-driver-docker', archive('openshell-driver-docker'))])
            self.assertFalse(any(path.stat().st_mode & 0o7000 for path in [payload, *payload.rglob('*')]))
            self.assertEqual(sorted(path.name for path in (payload / 'bin').iterdir()),
                             ['openshell', 'openshell-driver-docker', 'openshell-gateway'])

if __name__ == '__main__':
    unittest.main()
