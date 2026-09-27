import importlib.util
import json
from pathlib import Path
import subprocess
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

SCRIPT = Path(__file__).resolve().parents[1] / 'scripts/build_service_images.py'

class ServicePublisherTests(unittest.TestCase):
    def load(self):
        spec = importlib.util.spec_from_file_location('service_publisher', SCRIPT)
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        return module

    def test_profiles_are_fixed_accepted_commits_and_tags(self):
        m = self.load()
        self.assertEqual(m.PROFILES['signals']['revision'], 'a6a852e57fb7ee9ded27e91ffa56432011a839d1')
        self.assertEqual(m.PROFILES['signals']['tag'], '0.1.4')
        self.assertEqual(m.PROFILES['bridge']['revision'], '436e0bd38a84bfc2c6dc45c2480e58bab64a94eb')
        with self.assertRaises(ValueError): m.profile('other')

    def test_script_reuses_safety_but_builds_only_profile(self):
        m = self.load()
        for name in m.PROFILES:
            p = m.profile(name)
            for cache_only in (True, False):
                shell = m.build_script(p, cache_only)
                subprocess.run(['bash', '-n'], input=shell.encode(), check=True)
                self.assertIn('40 * 2**30', shell)
                self.assertIn('--keep-storage 120GB', shell)
                self.assertIn('docker-auth', shell)
                self.assertNotIn('examples/branch-agent', shell)
                self.assertIn(p['dockerfile'], shell)
                self.assertNotIn('--target', shell)
                self.assertIn(p['source'], shell)
                if name == 'bridge': self.assertIn(m.HORDE_IMAGE, shell)
                if not cache_only: self.assertIn('refusing existing immutable tag', shell)

    def test_job_reuses_dedicated_pool_cache_and_identity(self):
        m = self.load()
        adapter = m.lifecycle(m.profile('bridge'))
        spec = adapter.job(m.PROFILES['bridge']['revision'], 123, False)['spec']['template']['spec']
        self.assertEqual(spec['serviceAccountName'], 'adam-image-builder')
        self.assertEqual(spec['volumes'][0]['persistentVolumeClaim']['claimName'], 'adam-build-cache')
        self.assertEqual(spec['nodeSelector']['workload'], 'horde-build-x64')

    def test_reuse_verifies_profile_source_digest_and_base_without_job(self):
        m = self.load()
        for name in m.PROFILES:
            p = m.profile(name)
            digest = 'sha256:'+'b'*64
            receipt = {'sourceRevision':p['revision'], 'profile':name, 'cacheOnly':False, 'images':{p['image']:digest}}
            def inspect(ref):
                labels = m.labels(p)
                return {'RepoDigests':[ref], 'Config':{'Labels':labels}}
            with patch.object(m, 'lifecycle', side_effect=AssertionError('must not create a job')):
                result = m.verify_artifact(p, receipt, inspect)
            self.assertTrue(result['artifactIdentityVerified'])
            for field in ('sourceRevision','profile'):
                bad = dict(receipt, **{field:'wrong'})
                with self.assertRaises(ValueError): m.verify_artifact(p,bad,inspect)
            with self.assertRaises(ValueError):
                m.verify_artifact(p,receipt,lambda ref:{'RepoDigests':[ref],'Config':{'Labels':{}}})

    def test_tag_absence_and_uncertainty(self):
        m = self.load(); p = m.profile('signals')
        with patch.object(m.subprocess,'run',return_value=SimpleNamespace(returncode=1,stdout=b'',stderr=b'Error response from daemon: manifest unknown')):
            self.assertIsNone(m.existing_tag(p))
        with patch.object(m.subprocess,'run',return_value=SimpleNamespace(returncode=1,stdout=b'',stderr=b'unauthorized')):
            with self.assertRaises(RuntimeError): m.existing_tag(p)
        with patch.object(m.subprocess,'run',return_value=SimpleNamespace(returncode=0,stdout=json.dumps({'digest':'sha256:'+'c'*64}).encode(),stderr=b'')):
            self.assertEqual(m.existing_tag(p),'sha256:'+'c'*64)

    def test_source_only_accepted_revision_and_expected_remote(self):
        m = self.load(); p = m.profile('signals')
        with patch.object(m.subprocess,'check_output',return_value=b'https://github.com/other/signals.git\n'):
            with self.assertRaises(ValueError): m.validate_source('/tmp/repo',p)

    def test_existing_tag_reconciliation_does_not_submit_build(self):
        m = self.load(); p = m.profile('signals'); digest = 'sha256:'+'b'*64
        def inspect(ref):
            return {'RepoDigests':[ref], 'Config':{'Labels':m.labels(p)}}
        adapter = SimpleNamespace(inspect_existing=inspect)
        with tempfile.TemporaryDirectory() as tmp:
            args = SimpleNamespace(profile='signals', repo=tmp, receipt=tmp+'/receipt.json',
                                   reuse_receipt=None, render=False, cache_only=False)
            with patch.object(m,'validate_source'), patch.object(m,'lifecycle',return_value=adapter), patch.object(m,'existing_tag',return_value=digest):
                m.run(args)
            receipt = json.loads(Path(args.receipt).read_text())
            self.assertTrue(receipt['existingTagReconciled'])
            self.assertTrue(receipt['artifactIdentityVerified'])
            self.assertEqual(Path(args.receipt).stat().st_mode & 0o777, 0o600)

    def test_reuse_cli_path_never_constructs_lifecycle(self):
        m = self.load(); p = m.profile('bridge'); digest = 'sha256:'+'b'*64
        adapter = SimpleNamespace(inspect_existing=lambda ref: {'RepoDigests':[ref], 'Config':{'Labels':m.labels(p)}})
        with tempfile.TemporaryDirectory() as tmp:
            src = Path(tmp)/'previous.json'
            src.write_text(json.dumps({'profile':'bridge','sourceRevision':p['revision'],'cacheOnly':False,'images':{p['image']:digest}}))
            args = SimpleNamespace(profile='bridge',reuse_receipt=src,receipt=tmp+'/verified.json')
            with patch.object(m,'load_base',return_value=adapter), patch.object(m,'lifecycle',side_effect=AssertionError('no job')):
                m.run(args)
            self.assertTrue(json.loads(Path(args.receipt).read_text())['artifactIdentityVerified'])

    def test_adaptation_is_isolated_and_template_changes_fail_closed(self):
        m = self.load()
        base = m.load_base()
        original = base.build_script(False)
        m.lifecycle(m.profile('signals')).build_script(False)
        self.assertEqual(base.build_script(False),original)
        self.assertIn('examples/branch-agent/Dockerfile',original)
        with patch.object(m,'load_base',return_value=SimpleNamespace(build_script=lambda _: 'changed template')):
            with self.assertRaises(ValueError): m.build_script(m.profile('bridge'),False)

    def test_unknown_or_malformed_tag_metadata_holds(self):
        m = self.load(); p = m.profile('signals')
        for output in (b'{}',b'{"digest":"latest"}',b'not json'):
            with patch.object(m.subprocess,'run',return_value=SimpleNamespace(returncode=0,stdout=output,stderr=b'')):
                with self.assertRaises(ValueError): m.existing_tag(p)
        with patch.object(m.subprocess,'run',return_value=SimpleNamespace(returncode=1,stdout=b'',stderr=b'docker: command not found')):
            with self.assertRaises(RuntimeError): m.existing_tag(p)

    def test_wrong_commit_never_archives_source(self):
        m = self.load(); adapter = m.lifecycle(m.profile('signals'))
        with patch.object(m,'validate_source',side_effect=AssertionError('wrong source must fail first')):
            with self.assertRaises(ValueError): adapter.source_archive('/tmp/repo','a'*40,Path('/tmp/unused.tar'))

    def test_uncertain_submission_retains_shared_lock(self):
        m = self.load(); p = m.profile('signals'); adapter = m.lifecycle(p)
        calls = []
        def kube(*args,**kwargs):
            calls.append(args)
            if args[:3] == ('create','-f','-'): raise subprocess.CalledProcessError(1,'kubectl')
            if args[:2] == ('delete','job'): return SimpleNamespace(returncode=1,stdout=b'',stderr=b'timeout')
            if args[:2] == ('get','pods'): return SimpleNamespace(returncode=0,stdout=b'{"items":[{"metadata":{"name":"still-running"}}]}',stderr=b'')
            if args[:2] == ('get','job'): return SimpleNamespace(returncode=0,stdout=b'{"kind":"Job"}',stderr=b'')
            return SimpleNamespace(returncode=0,stdout=b'',stderr=b'')
        with tempfile.TemporaryDirectory() as tmp:
            args = SimpleNamespace(repo=tmp,revision=p['revision'],cache_only=False,receipt=tmp+'/receipt.json')
            with patch.object(adapter,'kube',kube),patch.object(adapter,'source_archive',return_value=123):
                with self.assertRaises(subprocess.CalledProcessError): adapter.run(args)
        self.assertFalse(any(x[:2] == ('delete','configmap') for x in calls))

if __name__ == '__main__': unittest.main()
