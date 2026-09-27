import importlib.util
import unittest
from pathlib import Path

spec = importlib.util.spec_from_file_location('builder', Path(__file__).parents[1] / 'scripts/build_adam_images.py')
builder = importlib.util.module_from_spec(spec)
spec.loader.exec_module(builder)


class BuilderTests(unittest.TestCase):
    def test_rejects_untrusted_source_identity(self):
        for value in ('main', 'a' * 39, 'a' * 40 + ';curl bad', '../main'):
            with self.assertRaises(ValueError):
                builder.validate_revision(value)

    def test_job_has_no_github_or_source_bucket_dependency(self):
        job = builder.job('a' * 40, 1234, False)
        pod = job['spec']['template']['spec']
        self.assertEqual(pod['serviceAccountName'], 'adam-image-builder')
        self.assertEqual(pod['nodeSelector']['workload'], 'horde-build-x64')
        self.assertEqual(pod['volumes'][0]['persistentVolumeClaim']['claimName'], 'adam-build-cache')
        text = str(job)
        self.assertNotIn('GITHUB_TOKEN', text)
        self.assertNotIn('gs://', text)
        self.assertIn('sharing', builder.build_script(False))

    def test_warm_verification_cannot_publish(self):
        text = builder.build_script(True)
        self.assertNotIn('push=true', text)
        self.assertIn('type=cacheonly', text)

    def test_publication_export_preserves_docker_driver_cache(self):
        text = builder.build_script(False)
        # Docker's containerd-backed driver requires unpack; layer timestamp
        # rewriting conflicts even when unpack=false is supplied.
        self.assertNotIn('rewrite-timestamp=', text)
        self.assertIn('type=image,name=$ref,push=true', text)
        self.assertIn('--build-arg SOURCE_DATE_EPOCH=', text)
        self.assertNotIn('--provenance=false', text)

    def test_publication_holds_existing_and_uncertain_tags(self):
        text = builder.build_script(False)
        self.assertIn('refusing existing immutable tag', text)
        self.assertIn('cannot establish immutable tag absence', text)
        self.assertIn('SOURCE_DATE_EPOCH', text)
        self.assertIn('120GB', text)

    def test_publisher_storage_is_bounded_and_separate(self):
        resources = builder.resources()
        pvc = next(x for x in resources if x['kind'] == 'PersistentVolumeClaim')
        self.assertEqual(pvc['spec']['resources']['requests']['storage'], '200Gi')
        self.assertTrue(all(x['metadata'].get('namespace', 'adam-publisher') == 'adam-publisher' for x in resources))

    def test_existing_artifact_handoff_never_builds(self):
        revision = 'a' * 40
        digest = 'sha256:' + 'b' * 64
        receipt = {'sourceRevision': revision, 'cacheOnly': False,
                   'images': {'branch-agent': digest, 'adam-runs': digest}}
        def inspect(ref):
            return {'RepoDigests': [ref], 'Config': {'Labels': {
                'org.opencontainers.image.revision': revision,
                'org.opencontainers.image.source': 'https://github.com/gethamster/adam'}}}
        result = builder.verify_artifacts(receipt, revision, inspect)
        self.assertTrue(result['artifactIdentityVerified'])
        self.assertEqual(len(result['verifiedArtifacts']), 2)

    def test_existing_artifact_identity_mismatch_holds(self):
        receipt = {'sourceRevision': 'a'*40, 'cacheOnly': False,
                   'images': {'branch-agent': 'sha256:'+'b'*64, 'adam-runs': 'sha256:'+'b'*64}}
        with self.assertRaises(ValueError):
            builder.verify_artifacts(receipt, 'a'*40, lambda ref: {'RepoDigests': [ref], 'Config': {'Labels': {}}})
        with self.assertRaises(ValueError):
            builder.verify_artifacts(receipt, 'c'*40, lambda ref: {})

    def test_build_shell_syntax(self):
        import subprocess
        for cache_only in (True, False):
            subprocess.run(['bash', '-n'], input=builder.build_script(cache_only).encode(), check=True)

    def test_uncertain_submission_keeps_lock_until_pods_are_stopped(self):
        import json
        import subprocess
        import tempfile
        from types import SimpleNamespace
        from unittest.mock import patch
        calls = []
        def fake_kube(*args, **kwargs):
            calls.append(args)
            if args[:3] == ('create', '-f', '-'):
                raise subprocess.CalledProcessError(1, 'kubectl', stderr=b'lost response')
            if args[:2] == ('delete', 'job'):
                return SimpleNamespace(returncode=1, stdout=b'', stderr=b'timeout')
            if args[:2] == ('get', 'pods'):
                return SimpleNamespace(returncode=0, stdout=b'{"items":[{"metadata":{"name":"still-running"}}]}')
            if args[:2] == ('get', 'job'):
                return SimpleNamespace(returncode=0, stdout=b'{"kind":"Job"}')
            return SimpleNamespace(returncode=0, stdout=b'', stderr=b'')
        def archive(repo, revision, dest):
            dest.write_bytes(b'fake tracked source')
            return 123
        with tempfile.TemporaryDirectory() as tmp:
            args = SimpleNamespace(repo=tmp, revision='a'*40, cache_only=True, receipt=tmp+'/receipt.json')
            with patch.object(builder, 'kube', fake_kube), patch.object(builder, 'source_archive', archive):
                with self.assertRaises(subprocess.CalledProcessError):
                    builder.run(args)
        self.assertFalse(any(x[:2] == ('delete', 'configmap') for x in calls))

    def test_pod_phase_alone_does_not_admit_builder(self):
        self.assertFalse(builder.builder_running({'status': {'phase': 'Running'}}))
        self.assertFalse(builder.builder_running({'status': {'containerStatuses': [
            {'name': 'builder', 'state': {'waiting': {'reason': 'ImagePullBackOff'}}}]}}))
        self.assertTrue(builder.builder_running({'status': {'containerStatuses': [
            {'name': 'builder', 'state': {'running': {}}}]}}))

    def orchestrate(self, failed=False, contention=False, stream_lost=False):
        import json
        import subprocess
        import tempfile
        from types import SimpleNamespace
        from unittest.mock import patch
        calls = []
        poll = [0]
        def result(value=None, code=0):
            return SimpleNamespace(returncode=code, stdout=json.dumps(value).encode() if value is not None else b'', stderr=b'')
        def fake_kube(*args, **kwargs):
            calls.append(args)
            if args[:2] == ('create', 'configmap') and contention:
                raise subprocess.CalledProcessError(1, 'kubectl', stderr=b'AlreadyExists')
            if args[:2] == ('get', 'pods'):
                if any(x[:2] == ('delete', 'job') for x in calls):
                    return result({'items': []})
                poll[0] += 1
                state = {'waiting': {}} if poll[0] == 1 else {'running': {}}
                return result({'items': [{'metadata': {'name': 'owned-pod'}, 'status': {
                    'phase': 'Running', 'containerStatuses': [{'name': 'builder', 'state': state}]}}]})
            if args[:2] == ('get', 'pod'):
                receipt = {'sourceRevision': 'a'*40, 'cacheOnly': False, 'images': {'branch-agent': 'sha256:'+'b'*64}}
                return result({'status': {'containerStatuses': [{'name': 'builder', 'state': {
                    'terminated': {'exitCode': 1 if failed else 0, 'message': json.dumps(receipt)}}}]}})
            if args[:2] == ('get', 'job'):
                return result(None if '--ignore-not-found=true' in args else {'status': {'failed': int(failed)}})
            if args[:2] == ('get', 'configmap'):
                return result({'data': {'owner': 'test-owner'}})
            if args[0] == 'logs':
                return result({'bounded': True})
            return result()
        def archive(repo, revision, dest):
            dest.write_bytes(b'fake tracked source'); return 123
        with tempfile.TemporaryDirectory() as tmp:
            args = SimpleNamespace(repo=tmp, revision='a'*40, cache_only=False, receipt=tmp+'/receipt.json')
            with patch.object(builder, 'kube', fake_kube), patch.object(builder, 'source_archive', archive), \
                 patch.object(builder.uuid, 'uuid4', return_value=SimpleNamespace(hex='test-owner')), \
                 patch.object(builder.time, 'sleep'), patch.object(builder.subprocess, 'run', return_value=result(code=int(stream_lost))):
                if failed:
                    with self.assertRaises(RuntimeError): builder.run(args)
                elif contention:
                    with self.assertRaises(subprocess.CalledProcessError): builder.run(args)
                else:
                    builder.run(args)
                    self.assertTrue(Path(args.receipt).exists())
                    self.assertEqual(json.loads(Path(args.receipt).read_text())['logStreamInterrupted'], stream_lost)
                if not contention:
                    diagnostics = Path(args.receipt+'.diagnostics.json')
                    self.assertTrue(diagnostics.exists())
                    self.assertEqual(diagnostics.stat().st_mode & 0o777, 0o600)
                    self.assertIn('owned-pod/builder', json.loads(diagnostics.read_text())['containers'])
            return calls

    def test_success_releases_only_owned_lock_after_stop(self):
        calls = self.orchestrate()
        self.assertIn(('delete', 'configmap', 'adam-image-builder-lock'), calls)
        deleted = next(i for i,x in enumerate(calls) if x[:2] == ('delete','job'))
        captured = next(i for i,x in enumerate(calls) if x[0] == 'logs')
        self.assertLess(captured, deleted)

    def test_contended_lock_never_deletes_other_work(self):
        calls = self.orchestrate(contention=True)
        self.assertFalse(any(x[0] == 'delete' for x in calls))
        self.assertFalse(any(x[:2] == ('create','-f') for x in calls))

    def test_failed_publication_preserves_diagnostics_before_cleanup(self):
        calls = self.orchestrate(failed=True)
        self.assertTrue(any(x[0] == 'logs' for x in calls))
        self.assertIn(('delete', 'configmap', 'adam-image-builder-lock'), calls)

    def test_dropped_log_stream_keeps_success_and_diagnostics(self):
        self.orchestrate(stream_lost=True)

    def test_source_archive_rejects_links(self):
        import subprocess
        import tempfile
        from unittest.mock import patch
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)/'repo'; repo.mkdir()
            subprocess.run(['git','init','-q',str(repo)],check=True)
            (repo/'link').symlink_to('/etc/passwd')
            subprocess.run(['git','-C',str(repo),'add','link'],check=True)
            subprocess.run(['git','-C',str(repo),'-c','commit.gpgsign=false','-c','user.name=Test',
                '-c','user.email=test@example.invalid','commit','-qm','fixture'],check=True)
            revision = subprocess.check_output(['git','-C',str(repo),'rev-parse','HEAD'],text=True).strip()
            with self.assertRaises(ValueError): builder.source_archive(repo,revision,Path(tmp)/'source.tar')

    def test_index_config_is_bound_to_its_approved_child(self):
        import json
        from unittest.mock import patch
        top, child = 'sha256:' + 'b'*64, 'sha256:' + 'c'*64
        ref = builder.REGISTRY + '/adam-runs@' + top
        image = {'os': 'linux', 'architecture': 'amd64', 'config': {'Labels': {'revision': 'accepted'}}}
        remote = {'manifest': {'digest': top, 'manifests': [
            {'digest': child, 'platform': {'os': 'linux', 'architecture': 'amd64'}}]}, 'image': image}
        linked = {'manifest': {'digest': child}, 'image': image}
        with patch.object(builder.subprocess, 'check_output', side_effect=[json.dumps(remote).encode(), json.dumps(linked).encode()]) as call:
            self.assertEqual(builder.inspect_existing(ref)['Config'], image['config'])
            self.assertEqual(call.call_args_list[1].args[0][4], ref.split('@')[0]+'@'+child)
        linked['image'] = dict(image, config={'Labels': {'revision': 'different'}})
        with patch.object(builder.subprocess, 'check_output', side_effect=[json.dumps(remote).encode(), json.dumps(linked).encode()]):
            with self.assertRaises(ValueError): builder.inspect_existing(ref)

    def test_provenance_index_can_return_selected_direct_config(self):
        digest = 'sha256:' + 'b' * 64
        ref = builder.REGISTRY + '/adam-runs@' + digest
        remote = {'manifest': {'digest': digest, 'manifests': [
            {'platform': {'os': 'linux', 'architecture': 'amd64'}},
            {'platform': {'os': 'unknown', 'architecture': 'unknown'}}]},
            'image': {'os': 'linux', 'architecture': 'amd64',
                      'config': {'Labels': {'revision': 'accepted'}}}}
        self.assertEqual(builder.select_image(remote, ref)['Config']['Labels'],
                         {'revision': 'accepted'})
        remote['image']['architecture'] = 'arm64'
        with self.assertRaises(ValueError): builder.select_image(remote, ref)

    def test_provenance_index_preserves_top_digest_and_selects_amd64(self):
        digest = 'sha256:'+'b'*64
        ref = builder.REGISTRY+'/adam-runs@'+digest
        labels = {'org.opencontainers.image.revision': 'a'*40}
        remote = {'manifest': {'digest': digest, 'manifests': [
            {'platform': {'os': 'linux', 'architecture': 'amd64'}},
            {'platform': {'os': 'unknown', 'architecture': 'unknown'},
             'annotations': {'vnd.docker.reference.type': 'attestation-manifest'}},
            {'platform': {'os': 'linux', 'architecture': 'arm64'}}]},
            'image': {'linux/amd64': {'os': 'linux', 'architecture': 'amd64', 'config': {'Labels': labels}},
                      'linux/arm64': {'os': 'linux', 'architecture': 'arm64', 'config': {}}}}
        result = builder.select_image(remote, ref)
        self.assertEqual(result['RepoDigests'], [ref])
        self.assertEqual(result['Config']['Labels'], labels)
        remote['manifest']['manifests'].append({'platform': {'os': 'linux', 'architecture': 'amd64'}})
        with self.assertRaises(ValueError): builder.select_image(remote, ref)

    def test_single_manifest_and_digest_mismatch(self):
        digest = 'sha256:'+'b'*64
        remote = {'manifest': {'digest': digest}, 'image': {'os': 'linux', 'architecture': 'amd64', 'config': {}}}
        self.assertEqual(builder.select_image(remote, builder.REGISTRY+'/adam-runs@'+digest)['Config'], {})
        with self.assertRaises(ValueError):
            builder.select_image(remote, builder.REGISTRY+'/adam-runs@sha256:'+'c'*64)
