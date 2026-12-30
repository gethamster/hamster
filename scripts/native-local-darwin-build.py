#!/usr/bin/env python3
"""Build one owning Mac component and emit an assembler-compatible receipt.

No release selection, publication, installation, or runtime qualification occurs
here. The caller supplies the accepted source/version and retains build evidence.
"""
import argparse
import ast
import fcntl
import hashlib
import importlib.util
import json
import os
from pathlib import Path, PurePosixPath
import platform
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time

spec = importlib.util.spec_from_file_location('mac_assembly_contract', Path(__file__).with_name('native-local-darwin.py'))
assembly = importlib.util.module_from_spec(spec)
spec.loader.exec_module(assembly)
catalog_spec = importlib.util.spec_from_file_location('mac_track_catalog', Path(__file__).with_name('track_catalog.py'))
track_catalog = importlib.util.module_from_spec(catalog_spec)
catalog_spec.loader.exec_module(track_catalog)
helper_spec = importlib.util.spec_from_file_location('package_helper', Path(__file__).with_name('package-helper.py'))
helper = importlib.util.module_from_spec(helper_spec)
helper_spec.loader.exec_module(helper)
require = assembly.require
COMPONENTS = ('studio', 'system-helper', 'agent', 'zitadel', 'releases', 'signals', 'postgres', 'sandbox-agent', 'local-sandbox-access')
ENVIRONMENT = ('PATH', 'HOME', 'CARGO_HOME', 'RUSTUP_HOME', 'TMPDIR', 'SDKROOT',
               'SYSTEM_ARTIFACT_BUCKET', 'SYSTEM_PROJECT_ID', 'SYSTEM_INSTANCE_ID',
               'SCCACHE_DIR', 'SCCACHE_CACHE_SIZE')
RECIPES = {
    'studio': ('apps/studio/web/package-lock.json', 'apps/studio/server/Cargo.lock', 'LICENSE'),
    'system-helper': ('Cargo.lock', 'packages/system/Cargo.toml', 'LICENSE'),
    'agent': ('apps/agent/scripts/package.sh', 'apps/agent/scripts/native_package.py', 'apps/agent/Cargo.lock'),
    'zitadel': ('apps/studio/deploy/identity/build-native.py', 'apps/studio/deploy/identity/run.py',
                'apps/studio/deploy/identity/authorization.py'),
    'releases': ('Cargo.toml', 'Cargo.lock', 'LICENSE'),
    'signals': ('go.mod', 'go.sum', 'release.json', 'LICENSE'),
    'postgres': ('scripts/native-host-amd64-assets.json',),
    'sandbox-agent': ('apps/agent/scripts/sandbox_bundle.py',),
    'local-sandbox-access': ('packages/sandbox-access/Cargo.toml', 'packages/sandbox-access/Cargo.lock', 'LICENSE'),
}


def git(source, *arguments):
    return subprocess.check_output(['git', '-C', str(source), *arguments], stderr=subprocess.PIPE).decode().strip()


def source_identity(source, commit):
    require(assembly.hexadecimal(commit, 40) and source.is_dir() and source == source.resolve(),
            'Exact source commit and real source directory required')
    require(git(source, 'rev-parse', 'HEAD') == commit and not git(source, 'status', '--porcelain', '--untracked-files=all'),
            'Source must be clean and checked out at the accepted commit')
    return git(source, 'rev-parse', 'HEAD^{tree}')


def save(path, value):
    data = assembly.encoded(value)
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as file:
        temporary = Path(file.name)
        try:
            os.fchmod(file.fileno(), 0o600)
            file.write(data); file.flush(); os.fsync(file.fileno())
            os.replace(temporary, path)
        finally:
            temporary.unlink(missing_ok=True)


def environment(cache, jobs):
    require(type(jobs) is int and 1 <= jobs <= 32, 'Build jobs must be between 1 and 32')
    return {**{name: os.environ[name] for name in ENVIRONMENT if name in os.environ},
            'CARGO_TARGET_DIR': str(cache), 'CARGO_BUILD_JOBS': str(jobs), 'CARGO_INCREMENTAL': '0',
            # A release build fetches crates and packages directly; a builder-wide proxy must not decide it.
            'CARGO_HTTP_PROXY': '', 'npm_config_proxy': '', 'npm_config_https_proxy': ''}


def remapped(env, folders):
    """Rust records source paths for panic messages; map the builder's home, Cargo home
    and build folders to neutral names so binaries do not depend on where they were built.
    The last matching mapping wins, so more specific folders come later."""
    home = Path.home()
    cargo = Path(env.get('CARGO_HOME') or os.environ.get('CARGO_HOME') or home / '.cargo')
    flags = [flag for flag in (env.get('CARGO_ENCODED_RUSTFLAGS', '').split('\x1f')
                               if 'CARGO_ENCODED_RUSTFLAGS' in env else env.get('RUSTFLAGS', '').split()) if flag]
    mappings = [(home, '~'), (cargo, '/cargo')] + [(Path(folder), '/build/' + label) for label, folder in folders]
    flags += [f'--remap-path-prefix={folder}={label}' for folder, label in mappings]
    env = {name: value for name, value in env.items() if name != 'RUSTFLAGS'}
    return {**env, 'CARGO_ENCODED_RUSTFLAGS': '\x1f'.join(flags)}


ADAM = 'https://github.com/gethamster/adam.git'


def adam_source(work, sources):
    """Serve the private Adam SDK, which Studio links, from the `sdk` source input bundle.
    Without a supplied bundle (a developer build) Cargo fetches it with local credentials."""
    bundle = sources / 'sdk.bundle' if sources is not None else None
    if bundle is None or not bundle.is_file():
        return {}
    mirror = work / 'adam.git'
    subprocess.run(['git', 'clone', '--quiet', '--mirror', str(bundle), str(mirror)], check=True)
    return {'GIT_CONFIG_COUNT': '1', 'GIT_CONFIG_KEY_0': f'url.{mirror.as_uri()}.insteadOf',
            'GIT_CONFIG_VALUE_0': ADAM, 'CARGO_NET_GIT_FETCH_WITH_CLI': 'true'}


def execute(command, cwd, env, log):
    with log.open('xb') as output:
        os.chmod(log, 0o600)
        result = subprocess.run(command, cwd=cwd, env=env, stdout=output, stderr=subprocess.STDOUT)
    require(result.returncode == 0, 'Owning build command failed; retain the private build log')


def probe(command, cwd, env):
    value = subprocess.check_output(command, cwd=cwd, env=env, stderr=subprocess.STDOUT, timeout=30)
    require(len(value) <= 65536, 'Tool output exceeds evidence limit')
    return value.decode().strip()


def execution(catalog):
    require(catalog is not None, 'Agent build requires the existing native catalog execution configuration')
    value = catalog['applications']['manifest']['applications']['agent']['local']['execution']
    require(set(value) == {'profile', 'sandboxBackend', 'modelProvider', 'modelId', 'contextWindowTokens'}
            and value['profile'] == 'local' and type(value['contextWindowTokens']) is int,
            'Invalid existing Agent execution configuration')
    return value


def commands(component, source, cache, work, python, catalog=None):
    require(component in COMPONENTS, 'Unsupported Mac component')
    cargo = ['cargo', 'build', '--release', '--locked']
    if component == 'studio':
        return [(source / 'apps/studio/web', ['npm', 'ci', '--no-audit', '--no-fund']),
                (source / 'apps/studio/web', ['npm', 'run', 'build']),
                (source, [*cargo, '--manifest-path', 'apps/studio/server/Cargo.toml'])]
    if component == 'system-helper':
        return [(source, [*cargo, '--bin', 'system'])]
    if component == 'releases':
        return [(source, [*cargo, '--bin', 'releases'])]
    if component == 'local-sandbox-access':
        # It reads the sandbox policies the system helper writes, so it ships with them.
        return [(source, [*cargo, '--manifest-path', 'packages/sandbox-access/Cargo.toml', '--bin', 'system-sandbox-access'])]
    if component == 'signals':
        return [(source, ['go', 'build', '-p', '2', '-trimpath', '-ldflags=-s -w',
                          '-o', str(work / 'bin/signals'), './cmd/signals'])]
    if component == 'sandbox-agent':
        # Packaging only: the bundle comes from a Linux arm64 agent build (stage()).
        return []
    if component == 'postgres':
        # The PostgreSQL release the Linux build pins, built with one relocatable prefix and
        # only macOS system libraries: a Homebrew copy looks for its files under
        # /opt/homebrew and fails on any Mac without Homebrew's postgresql@17.
        asset = postgres_asset(source)
        archive, tree, prefix = work / 'postgresql.tar.bz2', work / 'postgresql-source', work / 'postgres-prefix'
        verify = ('import hashlib,sys; d=hashlib.sha256(open(sys.argv[1],"rb").read()).hexdigest(); '
                  'sys.exit(0 if d == sys.argv[2] else "PostgreSQL source differs from its pin")')
        return [(work, ['curl', '-fsSL', '--max-time', '900', '-o', str(archive), asset['url']]),
                (work, [python, '-c', verify, str(archive), asset['sha256']]),
                (work, ['mkdir', '-p', str(tree)]),
                (work, ['tar', '-xjf', str(archive), '-C', str(tree), '--strip-components', '1']),
                (tree, ['./configure', '--prefix=' + str(prefix), '--without-icu', '--without-readline',
                        '--without-openssl', '--without-zstd', '--without-lz4', '--without-gssapi']),
                (tree, ['make', '-j8']),
                (tree, ['make', 'install'])]
    if component == 'agent':
        configured = execution(catalog)
        return [(source, ['apps/agent/scripts/package.sh', '--execution-profile', configured['profile'],
            '--sandbox-backend', configured['sandboxBackend'], '--model-provider', configured['modelProvider'],
            '--model-id', configured['modelId'], '--context-window', str(configured['contextWindowTokens']),
            '--output', str(work / 'packages'), '--target-dir', str(cache)])]
    return [(source, [python, 'apps/studio/deploy/identity/build-native.py', '--work-dir', str(work / 'identity'),
                      '--output', str(work / 'identity-payload')])]


def stage_sandbox_agent(source, given, work, payload):
    """The in-sandbox agent a Mac installation's owner delivers into its Linux arm64 sandboxes.

    A Mac agent package cannot carry it (its executable is a Mac binary), so it comes from
    the Linux arm64 agent build: `given` is that build's package archive, whose
    `<package>/sandbox/` holds `agent.json` and `agent.tar.gz`, or a bundle directory.
    """
    require(given is not None, 'The sandbox agent needs the Linux arm64 agent package or bundle (--upstream-source)')
    given = Path(given).absolute()
    bundle = work / 'sandbox-bundle'
    bundle.mkdir()
    if given.is_dir():
        for name in ('agent.json', 'agent.tar.gz'):
            copy_plain(given / name, bundle / name)
    else:
        require(given.is_file() and not given.is_symlink(), 'Linux agent package must be a regular file')
        with tarfile.open(given) as package:
            for name in ('agent.json', 'agent.tar.gz'):
                members = [m for m in package.getmembers()
                           if m.isfile() and PurePosixPath(m.name).parts[1:] == ('sandbox', name)]
                require(len(members) == 1, f'Linux agent package lacks sandbox/{name}')
                with package.extractfile(members[0]) as stream, (bundle / name).open('xb') as target:
                    shutil.copyfileobj(stream, target)
    spec = importlib.util.spec_from_file_location('sandbox_bundle', source / 'apps/agent/scripts/sandbox_bundle.py')
    bundles = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(bundles)
    record = bundles.verify(bundle)
    with tarfile.open(bundle / 'agent.tar.gz') as archive:
        header = archive.extractfile('bin/system-agent').read(20)
    # ELF, 64-bit, little-endian, machine 0xB7 (AArch64): the sandbox architecture on a Mac.
    require(header[:5] == b'\x7fELF\x02' and header[18:20] == b'\xb7\x00', 'The sandbox agent is not a Linux arm64 executable')
    for name in ('agent.json', 'agent.tar.gz'):
        copy_plain(bundle / name, payload / name)
    return {'bundleDigest': record['digest'], 'contract': record['contract'],
            'package': {'path': str(given), 'sha256': assembly.sha(given) if given.is_file() else None}}


def relocation(name, links, prefixes):
    """install_name_tool arguments that make payload file NAME find its libraries in the payload's lib.

    A library id under the build prefix becomes @rpath/<file>; each link into the prefix's
    lib becomes @rpath/<file>; a search path into the prefix is removed; and a file that
    then loads through @rpath gains one search path relative to itself."""
    arguments = []
    inside = tuple(prefix.rstrip('/') + '/' for prefix in prefixes)
    for kind, path in links:
        if not path.startswith(inside):
            continue
        if kind == 'id':
            arguments += ['-id', '@rpath/' + PurePosixPath(path).name]
        elif kind == 'load':
            require(PurePosixPath(path).parent.name == 'lib', f'{name} links a build file outside lib: {path}')
            arguments += ['-change', path, '@rpath/' + PurePosixPath(path).name]
        else:
            arguments += ['-delete_rpath', path]
    loads_rpath = any(kind == 'load' and (path.startswith('@rpath/') or path.startswith(inside)) for kind, path in links)
    depth = len(PurePosixPath(name).parent.parts)
    search = '@loader_path' + ('/..' * (depth - 1) if PurePosixPath(name).parts[0] == 'lib' else '/..' * depth + '/lib')
    if loads_rpath and ('rpath', search) not in links:
        arguments += ['-add_rpath', search]
    return arguments


def relocate(payload, prefixes, source, env, probe_command):
    """Relocate every Mach-O file of a payload with relocation(), then sign it again (ad hoc):
    an ARM64 Mac refuses to run a binary whose signature no longer matches it."""
    changed = []
    for path in sorted(item for item in payload.rglob('*') if item.is_file() and not item.is_symlink()):
        with path.open('rb') as stream:
            if stream.read(4) != b'\xcf\xfa\xed\xfe':
                continue
        name = path.relative_to(payload).as_posix()
        arguments = relocation(name, assembly.macho_links(path), prefixes)
        if not arguments:
            continue
        probe_command(['install_name_tool', *arguments, str(path)], source, env)
        probe_command(['codesign', '--force', '--sign', '-', str(path)], source, env)
        changed.append(name)
    return changed


def postgres_asset(source):
    asset = assembly.load(source / 'scripts/native-host-amd64-assets.json')['assets']['postgresql']
    require(re.fullmatch(r'https://ftp\.postgresql\.org/pub/source/v[0-9.]+/postgresql-[0-9.]+\.tar\.bz2', asset['url'])
            and re.fullmatch(r'[0-9a-f]{64}', asset['sha256']), 'Invalid PostgreSQL source pin')
    return asset


def copy_plain(source, destination):
    require(not source.is_symlink(), 'Owning output contains a symlink')
    if source.is_dir():
        destination.mkdir(parents=True)
        for child in sorted(source.iterdir()):
            copy_plain(child, destination / child.name)
    else:
        require(source.is_file(), 'Owning output must be a regular file or directory')
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(source, destination)


def unpack_agent(archive, payload):
    require(archive.is_file() and not archive.is_symlink() and archive.stat().st_size <= assembly.MAX_ARCHIVE,
            'Owning Agent archive must be a bounded regular file')
    roots, seen, total = set(), set(), 0
    with tarfile.open(archive) as bundle:
        for member in bundle:
            path = PurePosixPath(member.name)
            require(path.parts and assembly.relative(member.name) and member.name not in seen and member.size >= 0
                    and not member.mode & 0o7000 and (member.isfile() or member.isdir()), 'Unsafe Agent package member')
            roots.add(path.parts[0]); seen.add(member.name); total += member.size
            require(len(roots) == 1 and len(seen) <= 100000 and total <= assembly.MAX_PAYLOAD, 'Agent package exceeds bounds')
            target = payload.joinpath(*path.parts)
            if member.isdir():
                target.mkdir(parents=True, exist_ok=True)
            else:
                target.parent.mkdir(parents=True, exist_ok=True)
                with bundle.extractfile(member) as stream, target.open('xb') as output:
                    shutil.copyfileobj(stream, output)
                target.chmod(member.mode)
    require(len(roots) == 1, 'Agent package is empty')
    return payload / roots.pop()


def identity_constants(source):
    path = source / RECIPES['zitadel'][0]
    wanted = {'REVISION', 'SOURCE_SHA256', 'BEFORE', 'AFTER'}
    values = {}
    for node in ast.parse(path.read_text()).body:
        if isinstance(node, ast.Assign) and len(node.targets) == 1 and isinstance(node.targets[0], ast.Name):
            name = node.targets[0].id
            if name in wanted:
                values[name] = ast.literal_eval(node.value)
    require(set(values) == wanted and assembly.hexadecimal(values['REVISION'], 40), 'Pinned identity recipe is incomplete')
    return values


def verify_helper(payload, version, source, work, env, probe_command):
    cli = payload / 'bin/system'
    require(probe_command([str(cli), '--version'], source, env) == 'system ' + version, 'Built helper version differs')
    helper.check_reader(probe_command([str(cli), '--release-trust-sha384'], source, env), source / 'distribution')
    manifest = track_catalog.load(source / 'distribution/tracks.example.json', env=env)
    path = work / 'resolved-tracks.json'
    save(path, manifest)
    valid = json.loads(probe_command([str(cli), 'tracks', 'validate', str(path)], source, env))
    require(valid == {'schema_version':1,'valid':True}, 'Built helper cannot validate tracks')
    entry = manifest['tracks']['general-release']
    target = sorted(entry['targets'])[0]
    resolved = json.loads(probe_command([str(cli), 'tracks', 'resolve', str(path), 'general-release', target], source, env))
    digest = hashlib.sha256(json.dumps(entry, sort_keys=True, separators=(',', ':'), ensure_ascii=False).encode()).hexdigest()
    require(resolved == {'track':'general-release','release':entry,'manifest_digest':digest}, 'Built helper track resolution differs')
    bad = work / 'invalid-tracks.json'
    save(bad, {**manifest, 'schema_version':99})
    try:
        probe_command([str(cli), 'tracks', 'validate', str(bad)], source, env)
    except subprocess.CalledProcessError:
        return {'version':version,'manifest_digest':digest,'invalid_schema_rejected':True}
    raise ValueError('Built helper accepted an unsupported track schema')


def stage(component, source, cache, work, payload, catalog, python, env, probe_command, upstream):
    owning = {}
    if component in ('studio', 'system-helper', 'releases', 'signals', 'local-sandbox-access'):
        copy_plain(source / 'LICENSE', payload / 'LICENSE')
    if component == 'studio':
        copy_plain(cache / 'release/studio', payload / 'studio/bin/studio')
        copy_plain(source / 'apps/studio/web/dist', payload / 'studio/web')
        copy_plain(source / 'apps/studio/server/crates/studio-db/migrations', payload / 'studio/migrations')
    elif component == 'system-helper':
        for name in ('system',):
            copy_plain(cache / 'release' / name, payload / 'bin' / name)
    elif component == 'releases':
        copy_plain(cache / 'release/releases', payload / 'bin/releases')
    elif component == 'local-sandbox-access':
        copy_plain(cache / 'release/system-sandbox-access', payload / 'bin/system-sandbox-access')
    elif component == 'signals':
        copy_plain(work / 'bin/signals', payload / 'bin/signals')
        owning = {'goBuildInfo': probe_command(['go', 'version', '-m', str(payload / 'bin/signals')], source, env)}
    elif component == 'sandbox-agent':
        owning = stage_sandbox_agent(source, upstream, work, payload)
    elif component == 'postgres':
        prefix = work / 'postgres-prefix'
        for name in ('bin', 'lib', 'share'):
            # Library version links (libpq.dylib -> libpq.5.dylib) become plain copies.
            shutil.copytree(prefix / name, payload / name, symlinks=False)
        copy_plain(work / 'postgresql-source/COPYRIGHT', payload / 'COPYRIGHT')
        # `make install` links each program and library to the build prefix by absolute
        # path; the installed copy must find its own libraries wherever it is unpacked.
        relocated = relocate(payload, {str(prefix), str(prefix.resolve())}, source, env, probe_command)
        # The extension build kit (lib/pgxs) records the build's own folders and is not used
        # by an installation; pkg-config files find their prefix from their own location.
        shutil.rmtree(payload / 'lib/pgxs')
        for config in sorted((payload / 'lib/pkgconfig').glob('*.pc')):
            text = config.read_text()
            for folder in sorted({str(prefix), str(prefix.resolve())}, key=len, reverse=True):
                text = text.replace(folder, '${pcfiledir}/../..')
            config.write_text(text)
        linked = probe_command(['otool', '-L', str(payload / 'bin/postgres')], source, env)
        require('/opt/homebrew' not in linked and '/usr/local' not in linked, 'PostgreSQL links outside macOS')
        owning_relocated = sorted(relocated)
        asset = postgres_asset(source)
        owning = {'sourceUrl': asset['url'], 'sourceSha256': asset['sha256'], 'linked': linked,
                  'relocated': owning_relocated}
    elif component == 'agent':
        archives = list((work / 'packages').glob('*.tar.gz'))
        require(len(archives) == 1, 'Expected exactly one owning Agent archive')
        package = unpack_agent(archives[0], payload)
        probe_command([python, str(source / 'apps/agent/scripts/native_package.py'), 'verify', '--package', str(package)], source, env)
        manifest = assembly.load(package / 'manifest.json')
        require(manifest['source']['gitCommit'] == git(source, 'rev-parse', 'HEAD') and manifest['source']['dirty'] is False
                and manifest['platform'] == {'os':'Darwin', 'architecture':'arm64', 'rustTarget':'aarch64-apple-darwin'}
                and manifest['build']['execution'] == execution(catalog), 'Owning Agent identity or execution configuration differs')
        owning = {'archive':str(archives[0]), 'sha256':assembly.sha(archives[0]), 'bytes':archives[0].stat().st_size,
                  'packagePath':package.relative_to(payload).as_posix(), 'execution':manifest['build']['execution']}
    else:
        copy_plain(work / 'identity-payload', payload)
        identity = assembly.load(payload / 'identity-build.json')
        constants = identity_constants(source)
        source_archive = work / 'identity/source.tar.gz'
        require(identity.get('upstreamCommit') == constants['REVISION'] and identity.get('sourceSha256') == constants['SOURCE_SHA256']
                and identity.get('platform') == assembly.PLATFORM and identity.get('loopbackOnly') is True
                and identity.get('binarySha256') == assembly.sha(payload / 'bin/zitadel')
                and assembly.sha(source_archive) == constants['SOURCE_SHA256'], 'Owning identity provenance differs')
        require(upstream is not None and git(upstream, 'rev-parse', constants['REVISION'] + '^{tree}'), 'Pinned identity source repository required')
        patch = hashlib.sha256((constants['BEFORE'] + '\n' + constants['AFTER']).encode()).hexdigest()
        require(identity.get('listenerPatchSha256') == patch, 'Identity listener patch differs')
        for helper in ('run.py', 'authorization.py'):
            require(assembly.sha(payload / 'bin' / helper) == assembly.sha(source / 'apps/studio/deploy/identity' / helper),
                    'Identity helper differs from owning recipe')
        owning = {'sourceCommit':constants['REVISION'], 'sourceTree':git(upstream, 'rev-parse', constants['REVISION'] + '^{tree}'),
                  'sourceArchive':{'path':str(source_archive),'sha256':assembly.sha(source_archive),'bytes':source_archive.stat().st_size},
                  'listenerPatchSha256':patch}
    return owning


def build(component, source, commit, version, work, cache, output, *, catalog=None, upstream=None,
          upstream_archive=None, jobs=8, python=sys.executable, runner=execute, probe_command=probe,
          preparation_inputs=None, preparation_sources=None, without_preparation=None):
    require(platform.system() == 'Darwin' and platform.machine() == 'arm64', 'Build on a native Apple Silicon Mac')
    require(component in COMPONENTS and isinstance(version, str) and re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9._-]{0,127}', version),
            'Supported component and explicit release version required')
    source, work, cache, output = [Path(path).absolute() for path in (source, work, cache, output)]
    tree = source_identity(source, commit)
    if component == 'releases':
        declared = re.search(r'^version = "([^"\n]+)"$', (source / 'Cargo.toml').read_text(), re.M)
        require(declared is not None and declared[1] == version, 'Releases version differs from its owning package')
    if component == 'signals':
        require(assembly.load(source / 'release.json').get('version') == version,
                'Signals version differs from its owning release metadata')
    require(not work.exists() and not output.exists() and not work.is_symlink() and not output.is_symlink(),
            'Use new task-owned work and output directories; preserve earlier evidence')
    require(all(path == path.resolve() for path in (work, cache, output))
            and not work.is_relative_to(source) and not output.is_relative_to(source) and not output.is_relative_to(work)
            and not work.is_relative_to(output) and not work.is_relative_to(cache) and not cache.is_relative_to(work)
            and not output.is_relative_to(cache) and not cache.is_relative_to(output),
            'Build paths must not overlap source, cache, or output')
    # A Studio without the dependency preparation service is built only with a stated reason,
    # which the receipt records; the Mac release assembly then needs one too.
    require(without_preparation is None or (component == 'studio' and isinstance(without_preparation, str)
                                            and without_preparation.strip()),
            'Only a Studio build may leave out dependency preparation, with a stated reason')
    preparing = component == 'studio' and (source / 'packages/dependency-preparation').exists() and without_preparation is None
    if preparing:
        require(preparation_inputs is not None and preparation_sources is not None,
                'Studio requires verified preparation worker and controller inputs')
    expected_recipes = {name:assembly.sha(source / name) for name in RECIPES[component]}
    if component == 'agent': execution(catalog)
    if component == 'zitadel':
        constants = identity_constants(source)
        require(upstream is not None, 'Identity build requires its pinned upstream Git source')
        git(upstream, 'rev-parse', constants['REVISION'] + '^{tree}')
        if upstream_archive is not None:
            upstream_archive = Path(upstream_archive).absolute()
            require(upstream_archive.is_file() and not upstream_archive.is_symlink()
                    and assembly.sha(upstream_archive) == constants['SOURCE_SHA256'],
                    'Identity source archive differs from the owning recipe')
    cache.mkdir(parents=True, exist_ok=True)
    require(cache == cache.resolve() and not cache.stat().st_mode & 0o022, 'Build cache must be a real directory not writable by others')
    lock_path = cache / '.mac-component-build.lock'
    require(not lock_path.is_symlink(), 'Build cache lock must not be a symlink')
    with lock_path.open('a+') as lease:
        fcntl.flock(lease, fcntl.LOCK_EX | fcntl.LOCK_NB)
        return build_locked(component, source, commit, tree, version, work, cache, output,
                            expected_recipes, catalog, upstream, upstream_archive, jobs, python, runner, probe_command,
                            preparation_inputs, preparation_sources, without_preparation, preparing)


def build_locked(component, source, commit, tree, version, work, cache, output,
                 expected_recipes, catalog, upstream, upstream_archive, jobs, python, runner, probe_command,
                 preparation_inputs, preparation_sources, without_preparation, preparing):
    work.mkdir(parents=True, mode=0o700)
    if component == 'signals':
        (work / 'bin').mkdir()
    checkout = work / 'source'
    subprocess.run(['git', 'clone', '--quiet', '--shared', '--no-checkout', str(source), str(checkout)], check=True)
    subprocess.run(['git', '-C', str(checkout), 'checkout', '--quiet', '--detach', commit], check=True)
    require(source_identity(checkout, commit) == tree, 'Isolated checkout differs')
    source_archive = work / 'source.tar'
    subprocess.run(['git', '-C', str(checkout), 'archive', '--format=tar', '--output', str(source_archive), commit], check=True)
    source_input = {'path':str(source_archive),'sha256':assembly.sha(source_archive),'bytes':source_archive.stat().st_size}
    if component == 'zitadel' and upstream_archive is not None:
        (work / 'identity').mkdir()
        copy_plain(upstream_archive, work / 'identity/source.tar.gz')
    env = remapped(environment(cache, jobs), [('cache', cache), ('work', work), ('source', checkout)])
    if component == 'studio':
        env['GIT_SHA'] = commit
        env.update(adam_source(work, preparation_sources))
    tool_commands = {'python':[python,'--version']}
    if component in ('studio', 'system-helper', 'agent', 'releases', 'local-sandbox-access'): tool_commands['rustc'] = ['rustc','--version']
    if component == 'signals': tool_commands['go'] = ['go','version']
    if component in ('studio','zitadel'): tool_commands.update(node=['node','--version'], npm=['npm','--version'])
    if component == 'zitadel': tool_commands.update(go=['go','version'], pnpm=['pnpm','--version'])
    tools = {name:probe_command(command, checkout, env) for name, command in tool_commands.items()}
    if component == 'zitadel':
        require(re.match(r'Python 3\.(1[2-9]|[2-9][0-9])\.', tools['python']), 'Identity recipe requires Python 3.12 or newer')
    steps = []
    for index, (cwd, command) in enumerate(commands(component, checkout, cache, work, python, catalog)):
        step = {'command':command, 'cwd':str(cwd), 'started_at':time.time(), 'status':'running'}
        steps.append(step); save(work / 'steps.json', steps)
        try:
            log = work / f'step-{index}.log'
            runner(command, cwd, env, log)
            require(log.is_file() and not log.is_symlink(), 'Build step lacks its actual log')
        except Exception:
            step.update(status='failed', finished_at=time.time()); save(work / 'steps.json', steps)
            raise
        step.update(status='passed', exit_code=0, finished_at=time.time(),
                    log={'path':str(log),'sha256':assembly.sha(log),'bytes':log.stat().st_size})
        save(work / 'steps.json', steps)
    require(source_identity(source, commit) == tree and source_identity(checkout, commit) == tree
            and all(assembly.sha(checkout / name) == digest for name, digest in expected_recipes.items())
            and assembly.sha(source_archive) == source_input['sha256'],
            'Source or recipe changed during build')
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output.parent, prefix='.mac-component-') as temporary:
        staged = Path(temporary)
        payload = staged / 'payload'
        owning = stage(component, checkout, cache, work, payload, catalog, python, env, probe_command, upstream)
        preparation_evidence = []
        if preparing:
            spec = importlib.util.spec_from_file_location('native_preparation_package', checkout / 'scripts/dependency-preparation-package.py')
            preparation = importlib.util.module_from_spec(spec); spec.loader.exec_module(preparation)
            preparation_evidence = preparation.stage_inputs(checkout, preparation_inputs, preparation_sources,
                payload / 'studio/lib/dependency-preparation', 'linux/arm64')
        inventory = assembly.files(payload); assembly.host_binaries(payload, inventory)
        assembly.text_secrets(payload, inventory, component)
        if component == 'system-helper':
            owning = verify_helper(payload, version, checkout, work, env, probe_command)
        require(assembly.files(payload) == inventory, 'Payload changed during verification')
        component_commit = owning.get('sourceCommit', commit)
        component_tree = owning.get('sourceTree', tree)
        inputs = [{'sourceCommit':component_commit,'sourceTree':component_tree,
                   'recipeSourceCommit':commit,'recipes':expected_recipes,'toolVersions':tools,'buildSteps':steps,
                   'builderSha256':assembly.sha(Path(__file__)),
                   'packagingRecipeSha256':assembly.sha(Path(assembly.__file__)),'owningBuild':owning,
                   **({'withoutPreparation':without_preparation} if without_preparation is not None else {}),
                   'sourceArchive':owning.get('sourceArchive', source_input),
                   'recipeSource':{'sourceCommit':commit,'sourceTree':tree,'archive':source_input}}]
        receipt = {'schemaVersion':1,'artifact':component,'version':version,'sourceCommit':component_commit,
                   'platform':assembly.PLATFORM,'inputs':inputs + preparation_evidence,'files':inventory}
        save(staged / 'provenance.json', receipt)
        archive = staged / (component + '-darwin-arm64.tar.gz')
        assembly.archive(payload, inventory, archive)
        require(0 < archive.stat().st_size <= assembly.MAX_ARCHIVE, 'Built archive exceeds the native artifact limit')
        report = {'component':component,'version':version,'sourceCommit':component_commit,'sourceTree':component_tree,
                  'payload':str(output / 'payload'),'receipt':str(output / 'provenance.json'),
                  'archive':str(output / archive.name),'sha256':assembly.sha(archive),'bytes':archive.stat().st_size,
                  'published':False,'installed':False,'runtime_qualified':False}
        save(staged / 'build.json', report)
        require(not output.exists() and not output.is_symlink(), 'Output appeared during build')
        staged.rename(output)
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--component', choices=COMPONENTS, required=True)
    for name in ('source', 'work', 'cache', 'output'):
        parser.add_argument('--' + name, type=Path, required=True)
    parser.add_argument('--source-commit', required=True)
    parser.add_argument('--version', required=True)
    parser.add_argument('--catalog', type=Path)
    parser.add_argument('--upstream-source', type=Path)
    parser.add_argument('--upstream-archive', type=Path, help='Existing identity source archive; verified against its owning recipe')
    parser.add_argument('--preparation-inputs', type=Path, help='Verified retained worker artifact inputs')
    parser.add_argument('--preparation-sources', type=Path, help='Verified frozen SRE source bundle inputs')
    parser.add_argument('--without-preparation', metavar='REASON',
                        help='Studio only: leave out the dependency preparation service, for REASON (recorded)')
    parser.add_argument('--jobs', type=int, default=8)
    parser.add_argument('--python', default=sys.executable)
    args = parser.parse_args()
    report = build(args.component, args.source, args.source_commit, args.version, args.work, args.cache, args.output,
        catalog=assembly.load(args.catalog) if args.catalog else None, upstream=args.upstream_source,
        upstream_archive=args.upstream_archive, jobs=args.jobs, python=args.python,
        preparation_inputs=args.preparation_inputs, preparation_sources=args.preparation_sources,
        without_preparation=args.without_preparation)
    print(json.dumps(report, sort_keys=True))


if __name__ == '__main__': main()
