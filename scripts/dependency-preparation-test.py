#!/usr/bin/env python3
"""Installation boundary checks for dependency preparation."""
import importlib.util
import io
import json
from pathlib import Path
import tarfile
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch


def load(name):
    path = Path(__file__).with_name(name + '.py')
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class Installation(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)
        self.launch = load('local-dependency-preparation')
        self.launch.__file__ = str(self.root / 'launch.py')
        self.state = self.root / 'state'
        (self.state / 'config/sandbox').mkdir(parents=True)
        self.image = 'sha256:' + 'a' * 64
        (self.state / 'config/sandbox/prepared.json').write_text(json.dumps({'thread_image': self.image}))
        self.images = self.root / 'images'
        self.images.mkdir()
        (self.images / 'base.tar').write_bytes(b'image-fixture')
        (self.images / 'images.json').write_text(json.dumps({'thread-minion': {'id': self.image, 'file': 'base.tar'}}))
        (self.root / 'module.tar').write_bytes(b'implementation-fixture')
        worker = b'worker-fixture'
        with tarfile.open(self.root / 'worker.tar', 'w') as archive:
            entry = tarfile.TarInfo('bin/releases'); entry.size = len(worker)
            archive.addfile(entry, io.BytesIO(worker))
        import hashlib
        runtime = {'platform': 'linux/arm64', 'engine_image': 'engine@sha256:' + 'b' * 64,
                   'worker_archive': 'worker.tar', 'worker_archive_sha256': self.launch.digest(self.root / 'worker.tar'),
                   'worker_sha256': hashlib.sha256(worker).hexdigest(), 'preparation_module': 'module.tar',
                   'preparation_sha256': self.launch.digest(self.root / 'module.tar')}
        (self.root / 'installation.json').write_text(json.dumps({'runtime': runtime, 'controller': 'controller/local_service.py', 'python': {'archive': 'fixture.tar'}}))
        self.args = SimpleNamespace(state=self.state, images=self.images, releases=self.root / 'releases', studio_url='http://127.0.0.1:8080', port=17424)

    def initialize(self):
        with patch.dict('sys.modules', {'preparation_python': SimpleNamespace(unpack=lambda *_: '/fixture/python3.12')}):
            with patch.object(self.launch.subprocess, 'check_output', side_effect=['orbstack\n', 'linux/arm64\n']):
                self.launch.initialize(self.args)

    def test_a_releases_that_refuses_preparation_leaves_it_unavailable_not_the_install_failed(self):
        state = self.state / 'config/dependency-preparation'
        state.mkdir(parents=True)
        refusing = self.root / 'old-releases'
        refusing.write_text('#!/bin/sh\necho "provide explicit valid tenant/project scopes" >&2\nexit 1\n')
        refusing.chmod(0o755)
        (state / 'service.json').write_text(json.dumps({'releases': str(refusing), 'controller': 'unused', 'python': 'unused',
                                                        'studio_url': 'http://127.0.0.1:8080', 'port': 1}))
        (state / 'tokens.json').write_text(json.dumps({'preparation': 'p' * 40}))
        served = []
        with patch.object(self.launch, 'serve_unavailable', side_effect=served.append), patch('sys.stderr'):
            self.launch.serve(SimpleNamespace(state=self.state))
        self.assertEqual(served, [1])

    def test_restart_preserves_token_and_binds_actual_image(self):
        self.initialize()
        directory = self.state / 'config/dependency-preparation'
        before = (directory / 'tokens.json').read_bytes()
        self.initialize()
        self.assertEqual(before, (directory / 'tokens.json').read_bytes())
        env = json.loads((directory / 'studio-env.json').read_text())
        self.assertEqual(json.loads(env['STUDIO_DEPENDENCY_RUNTIMES_JSON'])[0]['base_image'], self.image)
        self.assertEqual((directory / 'studio-env.json').stat().st_mode & 0o777, 0o600)
        self.assertNotIn('STUDIO_MANAGED_RELEASES_TOKEN', env)

    def test_foreign_base_identity_is_rejected(self):
        (self.state / 'config/sandbox/prepared.json').write_text(json.dumps({'thread_image': 'sha256:' + 'f' * 64}))
        with self.assertRaisesRegex(ValueError, 'active standard thread image'): self.initialize()

    def test_corrupt_worker_never_becomes_executable(self):
        (self.root / 'worker.tar').write_bytes(b'corrupt')
        with self.assertRaisesRegex(ValueError, 'archive differs'): self.initialize()
        self.assertEqual(list((self.state / 'config/dependency-preparation').glob('worker-*')), [])

    def test_module_inventory_excludes_local_evidence(self):
        package = load('dependency-preparation-package')
        source = self.root / 'implementation'
        (source / 'src/package').mkdir(parents=True)
        for name in ['preparation.py', 'dagger.json', 'pyproject.toml', 'qualification.local.json', 'src/package/main.py']:
            (source / name).write_text('fixture')
        self.assertNotIn('qualification.local.json', package.implementation_files(source))
        self.assertIn('src/package/main.py', package.implementation_files(source))

    def test_catalog_refreshes_image_and_starts_before_studio(self):
        package = load('dependency-preparation-package')
        catalog = {'profile': {'artifacts': {'sandbox-images': {}}, 'services': {'studio': {'environment': {}}}},
                   'order': ['openshell-gateway', 'studio'], 'readiness': {},
                   'initialise': [{'arguments': ['sandbox', 'prepare'], 'unlessExists': 'config/sandbox/prepared.json'}]}
        package.configure_catalog(catalog)
        package.configure_catalog(catalog)
        self.assertEqual(catalog['order'], ['openshell-gateway', 'dependency-preparation', 'studio'])
        self.assertEqual(len(catalog['initialise']), 2)
        self.assertEqual(catalog['initialise'][0]['unlessExists'], 'config/sandbox/refresh-on-start')


    def test_preparation_takes_a_free_port_beside_the_mac_sandbox_owner(self):
        package = load('dependency-preparation-package')
        def catalog(services):
            return {'profile': {'artifacts': {'sandbox-images': {}}, 'services': services},
                    'order': ['studio'], 'readiness': {}, 'initialise': []}
        linux = catalog({'studio': {'environment': {}, 'ports': {'http': 17410}}})
        package.configure_catalog(linux)
        self.assertEqual(linux['profile']['services']['dependency-preparation']['ports'], {'http': 17424})
        mac = catalog({'studio': {'environment': {}, 'ports': {'http': 17410}},
                       'sandbox-owner': {'ports': {'http': 17424}}})
        package.configure_catalog(mac)
        package.configure_catalog(mac)
        self.assertEqual(mac['profile']['services']['dependency-preparation']['ports'], {'http': 17425})

class CatalogInputs(unittest.TestCase):
    def test_freezes_existing_identity_and_rejects_wrong_worker_authority(self):
        import copy
        wiring = load('preparation-catalog-inputs')
        pins = {'releases': {'commit': 'a' * 40}, 'sre': {'commit': 'b' * 40}}
        project = {'source': {'tenant_id': 'tenant', 'project_id': 'catalog'},
                   'recipe': '.dagger/native-catalog.json', 'platform': 'darwin/arm64',
                   'revision': 9, 'follow_artifact_inputs': True,
                   'artifact_inputs': {'components': {'preserved': True}}}
        detail = {'build': {'id': 'c' * 64, 'state': 'succeeded',
            'source': {'tenant_id': 'tenant', 'project_id': 'releases-arm', 'commit_sha': 'a' * 40},
            'configuration': {'platform': 'linux/arm64', 'required_checks': ['test']}},
            'result': {'outcome': {'status': 'succeeded', 'checks': [{'name': 'test', 'passed': True}],
                'artifacts': [{'name': 'releases', 'sha256': 'd' * 64, 'size': 12},
                              {'name': 'LICENSE', 'sha256': 'e' * 64, 'size': 20}]}}}
        sre = {'tenant_id': 'tenant', 'commit_sha': 'b' * 40}
        result = wiring.configure(project, detail, sre, pins)
        self.assertEqual(result['source'], project['source'])
        self.assertEqual(result['artifact_inputs']['components'], {'preserved': True})
        self.assertEqual({row['name'] for row in result['artifact_inputs']['preparation-worker']['artifacts']},
                         {'releases', 'LICENSE'})
        missing_license = copy.deepcopy(detail)
        missing_license['result']['outcome']['artifacts'].pop()
        with self.assertRaisesRegex(ValueError, 'LICENSE'):
            wiring.configure(project, missing_license, sre, pins)
        self.assertEqual(result['revision'], 10)
        self.assertFalse(result['follow_artifact_inputs'])
        self.assertFalse(result['follow_source_inputs'])
        for field, value in [('platform', 'linux/amd64'), ('preparation', {})]:
            invalid = copy.deepcopy(detail)
            invalid['build']['configuration'][field] = value
            with self.assertRaises(ValueError): wiring.configure(project, invalid, sre, pins)
        invalid = copy.deepcopy(detail)
        invalid['build']['source']['tenant_id'] = 'another-tenant'
        with self.assertRaises(ValueError): wiring.configure(project, invalid, sre, pins)


if __name__ == '__main__': unittest.main()
