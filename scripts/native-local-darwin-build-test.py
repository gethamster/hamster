#!/usr/bin/env python3
"""Receipt and isolation tests run fixture commands, never component builds."""
import copy
import fcntl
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


def module(name, filename):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(filename))
    value = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(value)
    return value


builder = module('mac_component_builder', 'native-local-darwin-build.py')
fixtures = module('mac_component_fixtures', 'native-local-darwin-test.py')
MACHO = fixtures.MACHO


def write_trust(distribution, active, bundle, installer):
    native = distribution / 'native'
    native.mkdir(exist_ok=True)
    (native / 'release-active-public-key.pem').write_bytes(active)
    (native / 'release-public-key.pem').write_bytes(bundle)
    (distribution / 'install.sh').write_bytes(b"""cat >"$WORK/release-public-key.pem" <<'EOF'\n""" + installer + b'EOF\n')


class ReaderTests(unittest.TestCase):
    def check(self, active=b'old\n', bundle=b'old\n', installer=b'old\n', built=b'old\n'):
        with tempfile.TemporaryDirectory() as root:
            write_trust(Path(root), active, bundle, installer)
            builder.helper.check_reader(hashlib.sha384(built).hexdigest(), Path(root))

    def test_stale_helper(self):
        with self.assertRaisesRegex(ValueError, 'Rebuild'):
            self.check(bundle=b'old\nnew\n')

    def test_removed_key_in_binary(self):
        with self.assertRaisesRegex(ValueError, 'Rebuild'):
            self.check(built=b'old\nretired\n')

    def test_installer_mismatch(self):
        with self.assertRaisesRegex(ValueError, 'Align'):
            self.check(installer=b'new\n')

    def test_empty_active_keys(self):
        with self.assertRaisesRegex(ValueError, 'Align'):
            self.check(active=b'', installer=b'')

    def test_rotation_with_historical_anchor(self):
        active = b'old\nnew\n'
        bundle = b'archive\n' + active
        self.check(active, bundle, active, bundle)


class RemapTests(unittest.TestCase):
    def test_rust_paths_name_no_home_cargo_home_or_build_folder(self):
        with patch.object(Path, 'home', return_value=Path('/Users/builder')):
            env = builder.remapped({'RUSTFLAGS': '-C target-cpu=apple-m1', 'CARGO_HOME': '/Users/builder/.cargo'},
                                   [('work', Path('/Users/builder/build/work'))])
        self.assertNotIn('RUSTFLAGS', env)
        self.assertEqual(env['CARGO_ENCODED_RUSTFLAGS'].split('\x1f'), [
            '-C', 'target-cpu=apple-m1',
            '--remap-path-prefix=/Users/builder=~',
            '--remap-path-prefix=/Users/builder/.cargo=/cargo',
            '--remap-path-prefix=/Users/builder/build/work=/build/work'])


class BuildTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name).resolve()
        self.source, self.cache = self.root / 'source', self.root / 'cache'
        self.source.mkdir()
        for args in (['init', '-q'], ['config', 'user.name', 'Fixture'], ['config', 'user.email', 'fixture@example.invalid']):
            subprocess.run(['git', '-C', str(self.source), *args], check=True)
        for name in {item for values in builder.RECIPES.values() for item in values}:
            path = self.source / name; path.parent.mkdir(parents=True, exist_ok=True); path.write_text('fixture\n')
        (self.source / 'Cargo.toml').write_text('[package]\nversion = "1.2.3"\n')
        (self.source / 'release.json').write_text('{"version":"1.2.3"}\n')
        (self.source / '.gitignore').write_text('target/\napps/studio/web/dist/\n')
        migrations = self.source / 'apps/studio/server/crates/studio-db/migrations'
        migrations.mkdir(parents=True); (migrations / '001.sql').write_text('SELECT 1;')
        self.manifest = {'schema_version':1,'tracks':{'general-release':{'components':{},'targets':{'local-darwin-arm64':{}},'feature_flags':{}}}}
        (self.source / 'distribution').mkdir()
        write_trust(self.source / 'distribution', b'old\n', b'old\n', b'old\n')
        (self.source / 'distribution/tracks.example.json').write_text(json.dumps(self.manifest))
        self.upstream = self.root / 'upstream'; self.upstream.mkdir()
        for args in (['init', '-q'], ['config', 'user.name', 'Fixture'], ['config', 'user.email', 'fixture@example.invalid']):
            subprocess.run(['git', '-C', str(self.upstream), *args], check=True)
        (self.upstream / 'source').write_text('identity')
        subprocess.run(['git','-C',str(self.upstream),'add','.'],check=True)
        subprocess.run(['git','-C',str(self.upstream),'commit','-qm','source'],check=True)
        self.upstream_commit = builder.git(self.upstream, 'rev-parse', 'HEAD')
        self.source_bytes = b'fixture source archive'
        self.upstream_archive = self.root / 'upstream.tar.gz'
        self.upstream_archive.write_bytes(self.source_bytes)
        recipe = self.source / builder.RECIPES['zitadel'][0]
        recipe.write_text('REVISION = ' + repr(self.upstream_commit) + '\nSOURCE_SHA256 = ' + repr(hashlib.sha256(self.source_bytes).hexdigest()) + '\nBEFORE = "before"\nAFTER = "after"\n')
        subprocess.run(['git','-C',str(self.source),'add','.'],check=True)
        subprocess.run(['git','-C',str(self.source),'commit','-qm','source'],check=True)
        self.commit = builder.git(self.source, 'rev-parse', 'HEAD')
        self.work, self.output = self.root / 'work', self.root / 'output'
        self.calls = []
        self.catalog = fixtures.portable.catalog()
        self.execution = dict(profile='local',sandboxBackend='process',modelProvider='chatgpt',modelId='gpt-6.1-sol',contextWindowTokens=32768)
        self.catalog['applications']['manifest']['applications']['agent']['local']['execution'] = self.execution

    def probe(self, command, cwd, env):
        if command[-1] == '--release-trust-sha384':
            return hashlib.sha384(b'old\n').hexdigest()
        if command[-1] == '--version':
            if command[0].endswith('/bin/system'): return 'system 1.2.3'
            return 'Python 3.12.13' if 'python' in command[0] else 'fixture version'
        if 'tracks' in command:
            if 'invalid-tracks.json' in command[-1]: raise subprocess.CalledProcessError(1, command)
            if 'validate' in command: return '{"schema_version":1,"valid":true}'
            entry = self.manifest['tracks']['general-release']
            digest = hashlib.sha256(json.dumps(entry, sort_keys=True, separators=(',', ':')).encode()).hexdigest()
            return json.dumps(dict(track='general-release',release=entry,manifest_digest=digest))
        return '{}'

    def binary(self, path):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(MACHO); path.chmod(0o755)

    def runner(self, command, cwd, env, log):
        self.calls.append((command,cwd,env))
        log.write_text('fixture command completed\n')
        if command[:3] == ['npm','run','build']:
            path = cwd / 'dist'; path.mkdir(); (path / 'index.html').write_text('web')
        if command[:2] == ['cargo','build']:
            names = (command[command.index('--bin') + 1],) if '--bin' in command else ('studio',)
            for name in names: self.binary(self.cache / 'release' / name)
        if command[:2] == ['go', 'build']:
            self.binary(Path(command[command.index('-o') + 1]))
        if command[0].endswith('package.sh'):
            output = Path(command[command.index('--output') + 1]); output.mkdir()
            package = self.work / 'owning-agent'; (package / 'bin').mkdir(parents=True)
            self.binary(package / 'bin/system-agent')
            manifest = dict(source=dict(gitCommit=self.commit,dirty=False),
                platform=dict(os='Darwin',architecture='arm64',rustTarget='aarch64-apple-darwin'),build=dict(execution=self.execution))
            (package / 'manifest.json').write_text(json.dumps(manifest))
            with tarfile.open(output / 'agent.tar.gz','w:gz') as archive:
                for path in sorted(package.rglob('*')):
                    archive.add(path,arcname='agent/' + path.relative_to(package).as_posix(),recursive=False)
        if 'build-native.py' in command[1]:
            output = Path(command[command.index('--output') + 1]); output.mkdir()
            self.binary(output / 'bin/zitadel')
            for name in ('run.py','authorization.py'):
                (output / 'bin' / name).write_bytes((cwd / 'apps/studio/deploy/identity' / name).read_bytes())
            source = self.work / 'identity'; source.mkdir(exist_ok=True); (source / 'source.tar.gz').write_bytes(self.source_bytes)
            (output / 'identity-build.json').write_text(json.dumps(dict(upstreamCommit=self.upstream_commit,
                sourceSha256=hashlib.sha256(self.source_bytes).hexdigest(),platform=builder.assembly.PLATFORM,loopbackOnly=True,
                listenerPatchSha256=hashlib.sha256(b'before\nafter').hexdigest(),binarySha256=builder.assembly.sha(output / 'bin/zitadel'))))

    def build(self, component, **kwargs):
        with patch.object(builder.platform,'system',return_value='Darwin'), patch.object(builder.platform,'machine',return_value='arm64'):
            return builder.build(component,self.source,self.commit,'1.2.3',self.work,self.cache,self.output,
                runner=kwargs.pop('runner',self.runner),probe_command=kwargs.pop('probe_command',self.probe),
                catalog=self.catalog,upstream=self.upstream,
                upstream_archive=self.upstream_archive if component=='zitadel' else None,**kwargs)

    def test_studio_preparation_is_required_and_retained_in_owning_payload(self):
        (self.source / 'packages/dependency-preparation').mkdir(parents=True)
        (self.source / 'packages/dependency-preparation/preparation.py').write_text('fixture')
        scripts = self.source / 'scripts'; scripts.mkdir(exist_ok=True)
        (scripts / 'dependency-preparation-package.py').write_text(
            "def stage_inputs(source, inputs, sources, destination, platform):\n"
            " assert platform == 'linux/arm64' and inputs.name == 'inputs' and sources.name == 'sources'\n"
            " destination.mkdir(parents=True)\n"
            " (destination / 'installation.json').write_text('{}')\n"
            " return [{'kind': 'verified-preparation-input'}]\n")
        subprocess.run(['git','-C',str(self.source),'add','.'],check=True)
        subprocess.run(['git','-C',str(self.source),'commit','-qm','preparation'],check=True)
        self.commit = builder.git(self.source, 'rev-parse', 'HEAD')
        with self.assertRaisesRegex(ValueError, 'verified preparation'):
            self.build('studio')
        self.assertEqual(self.calls, [])
        report = self.build('studio', preparation_inputs=self.root / 'inputs', preparation_sources=self.root / 'sources')
        self.assertTrue((Path(report['payload']) / 'studio/lib/dependency-preparation/installation.json').is_file())
        receipt = builder.assembly.load(Path(report['receipt']))
        self.assertEqual(receipt['inputs'][-1], {'kind': 'verified-preparation-input'})
        # Leaving preparation out needs a stated reason, which the receipt keeps.
        self.work, self.output = self.root / 'work-without', self.root / 'output-without'
        report = self.build('studio', without_preparation='no linux/arm64 worker build exists yet')
        self.assertFalse((Path(report['payload']) / 'studio/lib/dependency-preparation').exists())
        receipt = builder.assembly.load(Path(report['receipt']))
        self.assertEqual(receipt['inputs'][0]['withoutPreparation'], 'no linux/arm64 worker build exists yet')
        for component, reason in (('studio', ' '), ('agent', 'any reason')):
            self.work, self.output = self.root / f'work-{component}', self.root / f'output-{component}'
            with self.subTest(component=component), self.assertRaisesRegex(ValueError, 'stated reason'):
                self.build(component, without_preparation=reason)

    def test_studio_receipt_is_consumed_by_real_complete_catalog_assembler(self):
        with patch.dict(os.environ, {'SECRET_TOKEN':'excluded','DATABASE_URL':'excluded','SCCACHE_DIR':'/private/cache','SCCACHE_CACHE_SIZE':'4G'}):
            report = self.build('studio')
        receipt = builder.assembly.load(Path(report['receipt']))
        self.assertEqual(len(receipt['inputs'][0]['buildSteps']),3)
        self.assertEqual((Path(report['payload']) / 'LICENSE').read_bytes(), (self.source / 'LICENSE').read_bytes())
        self.assertEqual(receipt['inputs'][0]['packagingRecipeSha256'],builder.assembly.sha(Path(builder.assembly.__file__)))
        self.assertEqual(receipt['inputs'][0]['sourceTree'],builder.git(self.source,'rev-parse','HEAD^{tree}'))
        self.assertFalse(report['published']); self.assertFalse(report['runtime_qualified'])
        self.assertTrue(all('SECRET_TOKEN' not in env and 'DATABASE_URL' not in env for _,_,env in self.calls))
        self.assertTrue(all(env['SCCACHE_DIR'] == '/private/cache' and env['SCCACHE_CACHE_SIZE'] == '4G' for _,_,env in self.calls))
        self.assertFalse((self.source / 'apps/studio/web/dist').exists())
        self.assertEqual(builder.git(self.source,'status','--porcelain'),'')
        baseline = copy.deepcopy(self.catalog)
        baseline['profile']['services']['studio']['executable'] = 'studio/bin/studio'
        baseline['profile']['artifacts']['studio']['sourceCommit'] = 'b' * 40
        inputs, components = {}, {}
        for name, artifact in baseline['profile']['artifacts'].items():
            path = self.root / (name + '.tar.gz'); fixtures.bundle(path)
            artifact.update(sha256=builder.assembly.sha(path),bytes=path.stat().st_size)
            inputs[name] = {'archive':str(path)}
            components['postgres' if name=='postgresql' else name] = dict(version='1.2.3',source_commit=artifact['sourceCommit'],artifacts={})
        components['studio']['source_commit'] = self.commit
        entry = dict(release_id='fixture',generation=1,components=components,targets={},feature_flags={})
        tracks = dict(schema_version=1,tracks={name:copy.deepcopy(entry) for name in builder.assembly.TRACKS})
        inputs['studio'] = dict(payload=report['payload'],receipt=report['receipt'],repository=str(self.source))
        result = builder.assembly.assemble(tracks,'general-release',baseline,baseline,inputs,self.root/'assembled')
        self.assertEqual(result['profile']['artifacts']['studio']['sourceCommit'],self.commit)
        self.assertEqual(set(result['profile']['services']),set(baseline['profile']['services']))

    def test_helper_has_three_binaries_and_checks_version_tracks_and_rejection(self):
        report = self.build('system-helper')
        receipt = builder.assembly.load(Path(report['receipt']))
        self.assertEqual(set(receipt['files']),{'bin/system','LICENSE'})
        self.assertTrue(receipt['inputs'][0]['owningBuild']['invalid_schema_rejected'])

    def test_agent_preserves_catalog_execution_and_owner_verification(self):
        report = self.build('agent')
        receipt = builder.assembly.load(Path(report['receipt']))
        args = self.calls[0][0]
        self.assertEqual(args[args.index('--model-id')+1],self.execution['modelId'])
        self.assertEqual(receipt['sourceCommit'],self.commit)
        self.assertIn('agent/manifest.json',receipt['files'])
        self.assertEqual(receipt['inputs'][0]['owningBuild']['packagePath'],'agent')

    def test_identity_records_upstream_source_separately_from_system_recipe(self):
        report = self.build('zitadel')
        receipt = builder.assembly.load(Path(report['receipt']))
        item = receipt['inputs'][0]
        self.assertEqual(receipt['sourceCommit'],self.upstream_commit)
        self.assertEqual(item['recipeSource']['sourceCommit'],self.commit)
        self.assertEqual(item['sourceArchive']['sha256'],hashlib.sha256(self.source_bytes).hexdigest())

    def test_missing_mac_components_use_owning_sources_commands_and_receipts(self):
        for component, executable in [('releases', 'releases'), ('signals', 'signals')]:
            with self.subTest(component=component):
                self.work = self.root / (component + '-work')
                self.output = self.root / (component + '-output')
                report = self.build(component, jobs=2)
                receipt = builder.assembly.load(Path(report['receipt']))
                self.assertEqual(receipt['sourceCommit'], self.commit)
                self.assertEqual(set(receipt['files']), {'LICENSE', 'bin/' + executable})
                self.assertEqual(receipt['inputs'][0]['sourceTree'], builder.git(self.source, 'rev-parse', 'HEAD^{tree}'))
                command, cwd, env = self.calls[-1]
                self.assertEqual(env['CARGO_BUILD_JOBS'], '2')
                if component != 'releases':
                    self.assertEqual(command[:4], ['go', 'build', '-p', '2'])
                    self.assertEqual(cwd.name, 'source')
                    self.assertIn('goBuildInfo', receipt['inputs'][0]['owningBuild'])
                else:
                    self.assertEqual(command[-2:], ['--bin', 'releases'])

    def test_upstream_versions_cannot_be_relabelled(self):
        for component, filename in [('releases', 'Cargo.toml'), ('signals', 'release.json')]:
            with self.subTest(component=component):
                path = self.source / filename
                original = path.read_text()
                path.write_text(original.replace('1.2.3', '9.9.9'))
                subprocess.run(['git', '-C', str(self.source), 'add', filename], check=True)
                subprocess.run(['git', '-C', str(self.source), 'commit', '-qm', 'version changed'], check=True)
                self.commit = builder.git(self.source, 'rev-parse', 'HEAD')
                with self.assertRaisesRegex(ValueError, 'version differs'):
                    self.build(component)
                self.assertFalse(self.work.exists())
                self.assertEqual(self.calls, [])

    def test_identity_source_archive_is_verified_before_any_build(self):
        self.upstream_archive.write_bytes(b'changed')
        with self.assertRaisesRegex(ValueError,'Identity source archive differs'): self.build('zitadel')
        self.assertFalse(self.work.exists())
        self.assertEqual(self.calls,[])

    def test_failed_build_or_foreign_binary_never_publishes_a_receipt(self):
        def failed(command,cwd,env,log):
            log.write_text('failed'); raise ValueError('failed fixture')
        with self.assertRaises(ValueError): self.build('studio',runner=failed)
        self.assertFalse(self.output.exists())
        self.assertEqual(builder.assembly.load(self.work/'steps.json')[0]['status'],'failed')
        self.work = self.root / 'second-work'
        def foreign(command,cwd,env,log):
            self.runner(command,cwd,env,log)
            if command[:2] == ['cargo','build']:
                (self.cache/'release/studio').write_bytes(b'\x7fELF' + b'\0'*32)
        with self.assertRaisesRegex(ValueError,'foreign'):
            self.build('studio',runner=foreign)
        self.assertFalse(self.output.exists())

    def test_dirty_source_and_changed_source_during_build_are_rejected(self):
        (self.source / 'untracked').write_text('dirty')
        with self.assertRaisesRegex(ValueError,'clean'): self.build('studio')
        self.assertFalse(self.work.exists()); (self.source / 'untracked').unlink()
        def changed(command,cwd,env,log):
            self.runner(command,cwd,env,log)
            if command[:2] == ['cargo','build']: (cwd/'apps/studio/server/Cargo.lock').write_text('changed')
        with self.assertRaisesRegex(ValueError,'clean'): self.build('studio',runner=changed)
        self.assertFalse(self.output.exists())

    def test_host_existing_output_and_unsupported_component_fail_before_commands(self):
        with patch.object(builder.platform,'system',return_value='Linux'), self.assertRaises(ValueError):
            builder.build('studio',self.source,self.commit,'1.2.3',self.work,self.cache,self.output)
        self.output.mkdir()
        with self.assertRaisesRegex(ValueError,'new task-owned'): self.build('studio')
        self.output.rmdir()
        with self.assertRaisesRegex(ValueError,'Supported component'): self.build('not-supported')
        self.assertEqual(self.calls,[])

    def test_postgres_relocation_links_each_file_to_its_own_lib_folder(self):
        prefix = '/private/tmp/build/work-postgres/postgres-prefix'
        prefixes = {prefix, '/tmp/build/work-postgres/postgres-prefix'}
        libpq = prefix + '/lib/libpq.5.dylib'
        system = ('load', '/usr/lib/libSystem.B.dylib')
        self.assertEqual(builder.relocation('bin/initdb', [('load', libpq), system], prefixes),
                         ['-change', libpq, '@rpath/libpq.5.dylib', '-add_rpath', '@loader_path/../lib'])
        self.assertEqual(builder.relocation('lib/libecpg.6.dylib',
                                            [('id', prefix + '/lib/libecpg.6.dylib'),
                                             ('load', prefix + '/lib/libpgtypes.3.dylib'), system], prefixes),
                         ['-id', '@rpath/libecpg.6.dylib', '-change', prefix + '/lib/libpgtypes.3.dylib',
                          '@rpath/libpgtypes.3.dylib', '-add_rpath', '@loader_path'])
        self.assertEqual(builder.relocation('lib/postgresql/libpqwalreceiver.dylib',
                                            [('load', '/tmp/build/work-postgres/postgres-prefix/lib/libpq.5.dylib'),
                                             ('rpath', prefix + '/lib')], prefixes),
                         ['-change', '/tmp/build/work-postgres/postgres-prefix/lib/libpq.5.dylib',
                          '@rpath/libpq.5.dylib', '-delete_rpath', prefix + '/lib', '-add_rpath', '@loader_path/..'])
        # Nothing to change for a program that links only macOS, or already relocated.
        self.assertEqual(builder.relocation('bin/postgres', [system], prefixes), [])
        self.assertEqual(builder.relocation('bin/psql', [('load', '@rpath/libpq.5.dylib'),
                                                         ('rpath', '@loader_path/../lib')], prefixes), [])
        with self.assertRaisesRegex(ValueError, 'outside lib'):
            builder.relocation('bin/odd', [('load', prefix + '/share/odd.dylib')], prefixes)

    def test_busy_cache_never_overwrites_another_build(self):
        self.cache.mkdir()
        with (self.cache / '.mac-component-build.lock').open('a+') as lock:
            fcntl.flock(lock,fcntl.LOCK_EX | fcntl.LOCK_NB)
            with self.assertRaises(BlockingIOError): self.build('studio')
        self.assertFalse(self.work.exists())
        self.assertEqual(self.calls,[])

    def test_oversized_archive_is_not_exposed_as_a_completed_build(self):
        with patch.object(builder.assembly,'MAX_ARCHIVE',1), self.assertRaisesRegex(ValueError,'artifact limit'):
            self.build('studio')
        self.assertFalse(self.output.exists())

    def test_helper_version_and_identity_python_guard_fail_closed(self):
        original = self.probe
        def wrong_version(command,cwd,env):
            if command[0].endswith('/bin/system') and command[-1] == '--version': return 'system wrong'
            return original(command,cwd,env)
        with self.assertRaisesRegex(ValueError,'version differs'):
            self.build('system-helper',probe_command=wrong_version)
        self.assertFalse(self.output.exists())
        self.work = self.root / 'identity-work'
        def old_python(command,cwd,env):
            return 'Python 3.9.0' if 'python' in command[0] else original(command,cwd,env)
        count = len(self.calls)
        with self.assertRaisesRegex(ValueError,'Python 3.12'):
            self.build('zitadel',probe_command=old_python)
        self.assertEqual(len(self.calls),count)


if __name__ == '__main__': unittest.main()
