#!/usr/bin/env python3
"""Prove root-only metadata and image-bound Agent identity without Docker effects."""
import copy
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import shutil
import io
import struct
import tarfile
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location('kubernetes_metadata', Path(__file__).with_name('package-kubernetes-track.py'))
producer = importlib.util.module_from_spec(spec)
spec.loader.exec_module(producer)


def package(root):
    owner = producer.agent_package
    app = root / 'app'; app.mkdir(parents=True)
    (app / 'Cargo.toml').write_text('[package]\nname="fixture"\nversion="0.1.0"\n')
    (app / 'Cargo.lock').write_text('[[package]]\nname = "adam"\nversion = "0.1.29"\nsource = "git+https://github.com/gethamster/adam.git?rev=' + 'c'*40 + '#' + 'c'*40 + '"\n')
    (app / 'build.rs').write_text('fn main() {}\n')
    (app / 'LICENSE').write_text('fixture source license\n')
    kit = app / owner.KIT_FILE
    kit.parent.mkdir(parents=True)
    kit.write_text("Fixture thread-writing rules.\n")
    sources = owner.source_files(app)
    compile_dir = app / '.adam/compile'; compile_dir.mkdir(parents=True)
    discovery = app / '.adam/discovery'; discovery.mkdir()
    paths = ['.adam/compile/manifest.json','.adam/compile/module-map.json',
             '.adam/discovery/manifest.json','.adam/discovery/diagnostics.json']
    records = []
    for relative in paths:
        path = app / relative; path.write_text('{}\n')
        records.append(dict(path=relative,sha256=owner.digest(path)))
    graph = hashlib.sha256(':'.join(record['sha256'] for record in records).encode()).hexdigest()
    metadata = dict(status='ready',generator=dict(version='0.1.29'),
        compile=dict(manifest=records[0],moduleMap=records[1]),
        discovery=dict(manifest=records[2],diagnostics=records[3],summary=dict(errors=0),sourceGraphHash=graph))
    (compile_dir / 'compile-metadata.json').write_text(json.dumps(metadata))
    binary = root / 'bin/system-agent'; binary.parent.mkdir()
    header = bytearray(64); header[:4] = b'\x7fELF'; header[4:6] = b'\x02\x01'; struct.pack_into('<H',header,18,62)
    binary.write_bytes(header)
    sandbox = root / 'sandbox'; sandbox.mkdir()
    with tarfile.open(sandbox / 'agent.tar.gz', 'w:gz') as bundle:
        bundle.add(binary, 'bin/system-agent')
    (sandbox / 'agent.json').write_text(json.dumps(dict(schemaVersion=1, contract=1, digest='d'*64,
        archive=dict(name='agent.tar.gz', sha256=owner.digest(sandbox / 'agent.tar.gz'),
                     bytes=(sandbox / 'agent.tar.gz').stat().st_size))))
    (root / 'bin/native_package.py').write_text('# fixture verifier entrypoint\n')
    (root / 'manifest.schema.json').write_text('{}\n')
    source_sha = owner.source_digest(sources)
    binary_sha = owner.digest(binary)
    manifest = dict(formatVersion=1,application=dict(id='system-agent',version='0.1.0',revision='source:'+source_sha),
        source=dict(gitCommit='a'*40,dirty=False,sha256=source_sha,files=sources,packagedFiles=sources),
        adamSdk=owner.sdk_identity(app),platform=dict(os='Linux',architecture='x86_64',rustTarget='x86_64-unknown-linux-gnu'),
        build=dict(profile='release',rustc='fixture',execution=dict(profile='studio',sandboxBackend='openshell',
            modelProvider='vertex',modelId='gemini-4-hydrogen',contextWindowTokens=32768)),
        artifacts=dict(binarySha256=binary_sha,compiledManifestSha256=records[0]['sha256'],
            sourceGraphSha256=graph,nativeDeploymentId=owner.deployment_identity(graph,binary_sha)),files=owner.inventory(root))
    (root / 'manifest.json').write_text(json.dumps(manifest))
    owner.verify(root)
    return manifest


class FixtureDocker:
    def __init__(self, root, package_path):
        self.package = package_path
        self.commands, self.raw, self.local, self.containers = [], {}, {}, {}
        components = {}
        for name in ('agent','studio','postgres'):
            image_id = 'sha256:' + hashlib.sha256(name.encode()).hexdigest()
            value = dict(schemaVersion=2,config=dict(digest=image_id),layers=[])
            data = producer.encoded(value)
            digest = producer.sha(data)
            reference = 'docker.io/fixture/' + name + '@sha256:' + digest
            self.raw[reference] = data
            # Third-party recipe labels need not equal upstream source commits.
            labels = {'org.opencontainers.image.revision': 'a'*40 if name != 'postgres' else 'f'*40}
            self.local[reference] = dict(Id=image_id,Os='linux',Architecture='amd64',RepoDigests=[reference],Config=dict(Labels=labels))
            components[name] = dict(version=name+'-version',source_commit='a'*40,artifacts={producer.TARGET:
                dict(uri='oci://'+reference,sha256=digest,bytes=len(data))})
        entry = dict(generation=7,release_id='selected',feature_flags={},components=components,
                     targets={producer.TARGET:dict(components=list(components),manifest={})})
        self.root = dict(schema_version=1,tracks={name:copy.deepcopy(entry) for name in ('general-release','early-release','developer-preview')})

    def run(self, args):
        self.commands.append(args)
        if args[:4] == ['docker','buildx','imagetools','inspect']:
            return self.raw[args[4]] + b'\n'
        if args[:3] == ['docker','image','inspect']:
            return producer.encoded([self.local[args[3]]])
        if args[:2] == ['docker','create']:
            self.containers[args[args.index('--name')+1]] = args[-1]
            return b'created'
        if args[:2] == ['docker','cp']:
            container, path = args[2].split(':',1)
            assert path == '/opt/system-native'
            assert self.containers[container] == self.local[next(ref for ref in self.local if '/agent@' in ref)]['Id']
            shutil.copytree(self.package,Path(args[3]))
            return b''
        if args[:3] == ['docker','rm','--volumes']:
            del self.containers[args[3]]
            return b''
        raise AssertionError('unexpected command '+repr(args))


class MetadataTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(); self.addCleanup(self.temporary.cleanup)
        self.path = Path(self.temporary.name)
        self.manifest = package(self.path / 'agent')
        self.docker = FixtureDocker(self.path,self.path / 'agent')

    def generate(self, root=None):
        with producer.DockerImages(self.docker.run) as images:
            return producer.generate(root or self.docker.root,'developer-preview',images)

    def test_read_only_mirror_keeps_the_signed_digest_and_host_boundary(self):
        registry = '123456789012.dkr.ecr.us-west-2.amazonaws.com'
        digest = 'sha256:' + 'f' * 64
        old = 'us-central1-docker.pkg.dev/sample/registry/agent@' + digest
        images = producer.RegistryImages()
        with patch.dict(os.environ, SYSTEM_RELEASE_ECR_MIRROR=registry + '/team/platform'):
            self.assertEqual(images.location(old), (registry, 'team/platform/agent', digest))
            self.assertEqual(images.location('docker.io/library/nginx@' + digest),
                             ('registry-1.docker.io', 'library/nginx', digest))
            with self.assertRaises(ValueError):
                images.location(old.replace('/agent@', '/other@'))
        for bad in (registry + '.invalid/platform', registry + '/../platform', registry + '/team?x'):
            with patch.dict(os.environ, SYSTEM_RELEASE_ECR_MIRROR=bad), self.assertRaises(ValueError):
                images.location(old)
        with patch.dict(os.environ, SYSTEM_RELEASE_ECR_MIRROR=''):
            self.assertEqual(images.location(old), ('us-central1-docker.pkg.dev', 'sample/registry/agent', digest))

    def test_exact_root_fields_and_verified_agent_application_revision(self):
        before = copy.deepcopy(self.docker.root)
        result = self.generate()
        selected = before['tracks']['developer-preview']
        for name, row in result['components'].items():
            pin = selected['components'][name]
            self.assertEqual(row['version'],pin['version'])
            self.assertEqual(row['source_commit'],pin['source_commit'])
            self.assertEqual(row['image'],pin['artifacts'][producer.TARGET]['uri'][6:])
        self.assertEqual(result['components']['agent']['application_revision'],self.manifest['application']['revision'])
        self.assertEqual(result['components']['agent']['native_deployment_id'],self.manifest['artifacts']['nativeDeploymentId'])
        self.assertNotIn('application_revision',result['components']['studio'])
        self.assertNotIn('native_deployment_id',result['components']['studio'])
        self.assertEqual(self.docker.root,before)
        self.assertFalse(self.docker.containers)
        self.assertTrue(any(command[:2]==['docker','create'] for command in self.docker.commands))
        self.assertFalse(any(len(command)>1 and command[1] in ('run','start','build','pull','login') for command in self.docker.commands))

    def test_source_label_image_config_platform_digest_and_size_fail_before_copy(self):
        for field in ('source','Id','Architecture','RepoDigests','size'):
            docker = FixtureDocker(self.path,self.path/'agent'); self.docker = docker
            reference = next(ref for ref in docker.local if '/studio@' in ref)
            if field == 'source': docker.local[reference]['Config']['Labels']['org.opencontainers.image.revision'] = 'b'*40
            elif field == 'size': docker.root['tracks']['developer-preview']['components']['studio']['artifacts'][producer.TARGET]['bytes'] += 2
            else: docker.local[reference][field] = [] if field=='RepoDigests' else 'wrong'
            with self.subTest(field=field), self.assertRaises(ValueError): self.generate()
            self.assertFalse(any(command[:2]==['docker','create'] for command in docker.commands))

    def test_agent_package_must_match_image_source_and_all_file_hashes(self):
        for change in ('source','revision','deployment','binary'):
            manifest = copy.deepcopy(self.manifest)
            if change == 'source': manifest['source']['gitCommit'] = 'b'*40
            if change == 'revision': manifest['application']['revision'] = 'source:'+'b'*64
            if change == 'deployment': manifest['artifacts']['nativeDeploymentId'] = 'build:'+'b'*32
            (self.path/'agent/manifest.json').write_text(json.dumps(manifest))
            if change == 'binary': (self.path/'agent/bin/system-agent').write_bytes(b'changed')
            with self.subTest(change=change), self.assertRaises(ValueError): self.generate()
            self.assertFalse(self.docker.containers)

    def test_kubernetes_rejects_a_valid_local_process_agent_package(self):
        manifest = copy.deepcopy(self.manifest)
        manifest['build']['execution'] = dict(profile='local', sandboxBackend='process',
            modelProvider='chatgpt', modelId='gpt-6.1-sol', contextWindowTokens=32768)
        (self.path/'agent/manifest.json').write_text(json.dumps(manifest))
        with self.assertRaisesRegex(ValueError, 'studio.*OpenShell'):
            self.generate()
        self.assertFalse(self.docker.containers)

    def test_index_binds_selected_platform_leaf_and_config(self):
        reference = next(ref for ref in self.docker.raw if '/postgres@' in ref)
        leaf = self.docker.raw[reference]
        entry = dict(digest='sha256:'+producer.sha(leaf),size=len(leaf),platform=dict(os='linux',architecture='amd64'))
        index = producer.encoded(dict(schemaVersion=2,manifests=[entry]))
        index_ref = reference.split('@')[0]+'@sha256:'+producer.sha(index)
        self.docker.raw[index_ref] = index
        self.docker.local[index_ref] = copy.deepcopy(self.docker.local[reference])
        self.docker.local[index_ref]['RepoDigests'] = [index_ref]
        # A shared daemon may cache another architecture at the index alias.
        # Read the exact verified Linux AMD64 child instead.
        self.docker.local[index_ref]['Architecture'] = 'arm64'
        selected = self.docker.root['tracks']['developer-preview']['components']['postgres']
        selected['artifacts'][producer.TARGET] = dict(uri='oci://'+index_ref,sha256=producer.sha(index),bytes=len(index))
        self.assertEqual(self.generate()['components']['postgres']['image'],index_ref)
        malformed = producer.encoded(dict(schemaVersion=2,manifests=[entry,entry]))
        self.docker.raw[index_ref] = malformed
        # Even a newly authorized index must select exactly one matching leaf.
        new_ref=index_ref.split('@')[0]+'@sha256:'+producer.sha(malformed)
        self.docker.raw[new_ref]=malformed
        selected['artifacts'][producer.TARGET]=dict(uri='oci://'+new_ref,sha256=producer.sha(malformed),bytes=len(malformed))
        with self.assertRaisesRegex(ValueError,'one Linux AMD64'): self.generate()

    def test_failed_cleanup_and_tampered_manifest_cannot_report_success(self):
        original = self.docker.run
        def failed(arguments):
            if arguments[:3] == ['docker', 'rm', '--volumes']:
                raise ValueError('fixture cleanup failure')
            return original(arguments)
        with self.assertRaisesRegex(ValueError, 'remove owned'):
            with producer.DockerImages(failed) as images:
                producer.generate(self.docker.root, 'developer-preview', images)
        reference = next(iter(self.docker.raw))
        self.docker.raw[reference] += b'changed'
        with self.assertRaisesRegex(ValueError, 'checksum or byte length'):
            self.generate()

    def test_root_validation_rejects_unenrolled_target_and_noncanonical_oci(self):
        wrong = copy.deepcopy(self.docker.root)
        del wrong['tracks']['developer-preview']['targets'][producer.TARGET]
        with self.assertRaises(ValueError): self.generate(wrong)
        for uri in ('oci://localhost:5000/test@sha256:'+'a'*64,'oci://docker.io/a/../b@sha256:'+'a'*64):
            with self.assertRaises(ValueError): producer.image_reference(dict(uri=uri,sha256='a'*64,bytes=1))


class FixtureRegistry:
    """Serve the fixture images as registry objects; the agent's package is two layers."""
    def __init__(self, docker, package_path, extra_layer=None):
        self.objects, self.requests = {}, []
        def tar(entries):
            data = io.BytesIO()
            with tarfile.open(fileobj=data, mode='w:gz') as layer:
                for name, payload in entries:
                    info = tarfile.TarInfo(name)
                    if payload is None:
                        info.type = tarfile.DIRTYPE
                        layer.addfile(info)
                    else:
                        info.size, info.mode = len(payload), 0o755
                        layer.addfile(info, io.BytesIO(payload))
            return data.getvalue()
        files = sorted(path for path in package_path.rglob('*') if path.is_file())
        layers = [tar([('opt/system-native/' + str(path.relative_to(package_path)), path.read_bytes()) for path in files]
                      + [('opt/system-native/stale', b'old')]),
                  tar([('opt/system-native/.wh.stale', b'')] + (extra_layer or []))]
        for reference in list(docker.raw):
            name = reference.split('/')[2].split('@')[0]
            config = producer.encoded(dict(os='linux', architecture='amd64', config=dict(
                Labels=docker.local[reference]['Config']['Labels'])))
            digests = [] if name != 'agent' else layers
            for blob in (config, *digests):
                self.objects['sha256:' + producer.sha(blob)] = blob
            manifest = producer.encoded(dict(schemaVersion=2, config=dict(digest='sha256:' + producer.sha(config)),
                layers=[dict(digest='sha256:' + producer.sha(blob)) for blob in digests]))
            self.objects['sha256:' + producer.sha(manifest)] = manifest
            pin = docker.root['tracks']['developer-preview']['components'][name]['artifacts'][producer.TARGET]
            for entry in docker.root['tracks'].values():
                entry['components'][name]['artifacts'][producer.TARGET] = dict(
                    uri='oci://docker.io/fixture/' + name + '@sha256:' + producer.sha(manifest),
                    sha256=producer.sha(manifest), bytes=len(manifest))
        self.root = docker.root

    def open(self, request, timeout=None):
        url = request if isinstance(request, str) else request.full_url
        self.requests.append(url)
        if url.startswith('https://auth.docker.io/'):
            return io.BytesIO(b'{"token":"anonymous"}')
        return io.BytesIO(self.objects[url.rsplit('/', 1)[1]])


class RegistryReaderTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(); self.addCleanup(self.temporary.cleanup)
        self.path = Path(self.temporary.name)
        self.manifest = package(self.path / 'agent')

    def generate(self, registry):
        with producer.RegistryImages(opener=registry, artifact_token=lambda: 'unused') as images:
            return producer.generate(registry.root, 'developer-preview', images)

    def test_reads_pinned_images_and_agent_package_without_docker(self):
        registry = FixtureRegistry(FixtureDocker(self.path, self.path / 'agent'), self.path / 'agent')
        result = self.generate(registry)
        self.assertEqual(result['components']['agent']['native_deployment_id'], self.manifest['artifacts']['nativeDeploymentId'])
        self.assertTrue(all(url.startswith(('https://registry-1.docker.io/v2/fixture/', 'https://auth.docker.io/'))
                            for url in registry.requests))

    def test_ecr_publication_and_track_agree_on_registry_region(self):
        source = Path(__file__).resolve().parents[1] / '.dagger/src/system_build/registry.py'
        spec = importlib.util.spec_from_file_location('registry', source)
        registry = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(registry)
        host = '123456789012.dkr.ecr.us-west-2.amazonaws.com'
        self.assertEqual(registry.username(host + '/app/agent', 'agent'), 'AWS')
        for invalid in (host.replace('us-west-2', 'invalid'), host + '.invalid', host + ':443'):
            self.assertIsNone(producer.ECR_HOST.fullmatch(invalid))
            with self.assertRaises(ValueError):
                registry.username(invalid + '/app/agent', 'agent')

    def test_ecr_pins_use_only_matching_registry_credentials(self):
        host = '123456789012.dkr.ecr.us-west-2.amazonaws.com'
        registry = FixtureRegistry(FixtureDocker(self.path, self.path / 'agent'), self.path / 'agent')
        pin = registry.root['tracks']['developer-preview']['components']['agent']['artifacts'][producer.TARGET]
        pin['uri'] = pin['uri'].replace('docker.io', host)
        with patch.object(producer.subprocess, 'run') as aws, patch.object(registry, 'open', wraps=registry.open) as opened:
            aws.return_value.returncode = 0
            aws.return_value.stdout = json.dumps({'authorizationData': [
                {'proxyEndpoint': 'https://' + host, 'authorizationToken': 'fixture'}]})
            result = self.generate(registry)
            self.assertTrue(result['components']['agent']['image'].startswith(host + '/'))
            aws.assert_called_once()
            self.assertEqual(aws.call_args.args[0][3:7], ['--region', 'us-west-2', '--registry-ids', '123456789012'])
            requests = [call.args[0] for call in opened.call_args_list if getattr(call.args[0], 'host', None) == host]
            self.assertTrue(requests)
            for request in requests:
                self.assertEqual(request.unredirected_hdrs.get('Authorization'), 'Basic fixture')
                self.assertNotIn('Authorization', request.headers)
            aws.return_value.stdout = json.dumps({'authorizationData': [
                {'proxyEndpoint': 'https://other.example', 'authorizationToken': 'wrong'}]})
            with self.assertRaisesRegex(ValueError, 'does not match'):
                self.generate(registry)
            with self.assertRaises(ValueError):
                producer.image_reference(dict(pin, uri=pin['uri'].replace(host, host + '.example')))

    def test_agent_image_without_its_sandbox_bundle_is_refused(self):
        registry = FixtureRegistry(FixtureDocker(self.path, self.path / 'agent'), self.path / 'agent',
                                   extra_layer=[('opt/system-native/sandbox/.wh.agent.tar.gz', b'')])
        with self.assertRaises(ValueError):
            self.generate(registry)

    def test_tampered_registry_object_is_refused(self):
        registry = FixtureRegistry(FixtureDocker(self.path, self.path / 'agent'), self.path / 'agent')
        digest = next(key for key, value in registry.objects.items() if len(value) > 1000)
        registry.objects[digest] = registry.objects[digest] + b'x'
        with self.assertRaisesRegex(ValueError, 'differs from its digest'):
            self.generate(registry)


if __name__ == '__main__': unittest.main()
