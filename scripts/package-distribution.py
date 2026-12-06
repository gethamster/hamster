#!/usr/bin/env python3
"""Assemble a private System release from a clean, reviewed source commit."""
import argparse
import ctypes
import copy
import hashlib
import importlib.util
import io
import json
import os
import platform as host_platform
import re
from pathlib import Path
import shutil
import subprocess
import struct
import stat
import sys
import tarfile
import tempfile

ROOT = Path(__file__).resolve().parent.parent

def run(*args, cwd=ROOT):
    return subprocess.check_output(args, cwd=cwd, text=True).strip()

def sha(path):
    hasher = hashlib.sha256()
    with path.open('rb') as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b''):
            hasher.update(chunk)
    return hasher.hexdigest()

def _clone_archive(source, destination):
    names = os.fsencode(source), os.fsencode(destination)
    if any(b'\0' in name for name in names):
        raise ValueError('embedded null byte')
    clone = ctypes.CDLL(None, use_errno=True).clonefile
    clone.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_uint32]
    clone.restype = ctypes.c_int
    # CLONE_NOOWNERCOPY uses normal destination ownership, never source ownership.
    if clone(*names, 0x0002) != 0:
        error = ctypes.get_errno()
        raise OSError(error, os.strerror(error), os.fspath(source))


def _require_archive_identity(path, identity):
    current = path.lstat()
    require(stat.S_ISREG(current.st_mode) and (current.st_dev, current.st_ino) == identity,
            'Archive destination changed during cloning')


def copy_archive(source, destination, *, preserve_mode=True):
    """Clone new plain archives on Darwin; preserve the original copy fallback.

    Clones have independent inodes/data mutations. Packaging binds bytes and
    permissions, not native clone timestamps or birthtime.
    """
    ordinary_copy = shutil.copy if preserve_mode else shutil.copyfile
    source_path, destination_path = Path(source), Path(destination)
    if (sys.platform != 'darwin' or any(b'\0' in os.fsencode(p) for p in (source, destination))
            or os.path.lexists(destination) or source_path.is_symlink() or not source_path.is_file()):
        return ordinary_copy(source, destination)
    try:
        source_stat = source_path.lstat()
        eligible = not getattr(source_stat, 'st_flags', 0)
        mode = None
        if eligible and not preserve_mode:
            # Sample normal creation permissions without ever unlinking destination.
            with tempfile.TemporaryDirectory(prefix='.system-archive-mode-', dir=destination_path.parent) as private:
                with (Path(private) / 'mode').open('xb') as probe:
                    mode = stat.S_IMODE(os.fstat(probe.fileno()).st_mode)
    except OSError:
        eligible = False
    if not eligible:
        return ordinary_copy(source, destination)
    try:
        _clone_archive(source, destination)
    except (OSError, AttributeError):
        return ordinary_copy(source, destination)
    with destination_path.open('rb') as cloned:
        identity_stat = os.fstat(cloned.fileno())
        identity = identity_stat.st_dev, identity_stat.st_ino
        require(identity != (source_stat.st_dev, source_stat.st_ino), 'Archive clone aliases source')
        _require_archive_identity(destination_path, identity)
        final_mode = stat.S_IMODE(source_stat.st_mode) if preserve_mode else mode
        os.fchmod(cloned.fileno(), final_mode | stat.S_IWUSR)
        # Bind metadata and mode changes to the open clone, never a replaced path.
        # Clear source xattrs/resource forks; OS-managed provenance remains native.
        subprocess.run(['/usr/bin/xattr', '-cs', '/dev/fd/' + str(cloned.fileno())], check=True,
                       pass_fds=(cloned.fileno(),), stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        _require_archive_identity(destination_path, identity)
        os.fchmod(cloned.fileno(), final_mode)
        _require_archive_identity(destination_path, identity)
    return destination


# Only these known noncompiled producer/documentation/test files may differ from an
# archive's source. All other tracked paths AND modes must match; no directory waiver.
CLI_NON_BUILD_FILES = {
    'scripts/package-distribution.py', 'scripts/package_distribution_test.py',
    'scripts/package-docker-track.py', 'scripts/package-docker-track-test.py',
    'packages/system/tests/distribution_cli_archives.rs', 'docs/install.md',
    '.agents/oss-delivery/AGENTS.md', '.agents/oss-delivery/lock.json',
    '.agents/skills/verified-delivery/SKILL.md',
    '.agents/skills/verified-delivery/references/verification.md', 'AGENTS.md',
    '.github/workflows/check.yml', '.github/workflows/release-tracks.yml',
    'docs/release-tracks.md',
    'scripts/native-local-darwin-build.py', 'scripts/native-local-darwin-build-test.py',
    'scripts/native-local-darwin-release.py', 'scripts/native-local-darwin-release-test.py',
    'docs/native-updates.md',
    'scripts/release-public-smoke.mjs', 'scripts/release-public-smoke.test.mjs',
    'scripts/mirror-public-releases.py', 'scripts/public_release_mirror_test.py',
    'scripts/release_signatures.py',
    'scripts/release-track-automation.py', 'scripts/release_baseline_repair.py',
    'scripts/release_fixture_identity.py', 'scripts/release_fixture_transport.py',
    'scripts/release_preview_fixture.py', 'scripts/release_production_tests.py', 'scripts/release_test_manager.py', 'scripts/test_release_test_manager.py',
    'scripts/release_production_tests_test.py', 'scripts/test_release_fixture_identity.py',
    'scripts/test_release_fixture_transport.py', 'scripts/update-release-tracks-test.py',
    'distribution/install.sh',
}
CLI_TARGETS = {
    'aarch64-unknown-linux-gnu': ('linux/arm64', 'elf', 183),
    'x86_64-unknown-linux-gnu': ('linux/amd64', 'elf', 62),
    'aarch64-apple-darwin': ('darwin/arm64', 'macho', 0x100000c),
    'x86_64-apple-darwin': ('darwin/amd64', 'macho', 0x1000007),
}
CLI_BINARIES = {'bin/' + name for name in ('system',)}
CLI_LIBRARIES = {'x86_64-unknown-linux-gnu': {'lib/libgcc_s.so.1'}}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def hexadecimal(value, length):
    return isinstance(value, str) and len(value) == length and all(c in '0123456789abcdef' for c in value)


def verified_cli_source(commit, source, repo):
    require(hexadecimal(commit, 40) and hexadecimal(source, 40), 'Invalid CLI source commit')
    try:
        resolved = run('git', 'rev-parse', '--verify', commit + '^{commit}', cwd=repo)
        require(resolved == commit, 'CLI source must identify the exact commit')
        subprocess.run(['git', 'merge-base', '--is-ancestor', commit, source], cwd=repo,
                       check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        changed = subprocess.check_output(
            ['git', 'diff', '--name-only', '--no-renames', '-z', commit, source], cwd=repo
        ).decode().split('\0')
        require(all(not name or name in CLI_NON_BUILD_FILES for name in changed),
                'CLI source inputs differ from the distribution; rebuild the CLI')
        return run('git', 'rev-parse', commit + '^{tree}', cwd=repo)
    except subprocess.CalledProcessError as error:
        raise ValueError('CLI source commit is unavailable or not an ancestor') from error


def verify_cli_binary(stream, target):
    _, kind, machine = CLI_TARGETS[target]
    header = stream.read(32)
    if kind == 'elf':
        valid = len(header) == 32 and header[:6] == b'\x7fELF\x02\x01' and struct.unpack('<H', header[18:20])[0] == machine
    else:
        valid = (len(header) == 32 and header[:4] == b'\xcf\xfa\xed\xfe'
                 and struct.unpack('<I', header[4:8])[0] == machine
                 and struct.unpack('<I', header[12:16])[0] == 2)
    require(valid, 'CLI executable platform differs from selected target')
    return header


def verify_cli_library(stream, target):
    header = stream.read(32)
    require(target == 'x86_64-unknown-linux-gnu' and len(header) == 32
            and header[:7] == b'\x7fELF\x02\x01\x01'
            and struct.unpack('<HH', header[16:20]) == (3, 62),
            'CLI runtime library must be an x64 ELF shared object')
    return header


def verify_cli_override(target, evidence_path, source, repo):
    require(target in CLI_TARGETS, 'Unsupported CLI target')
    path = Path(evidence_path)
    require(path.is_file() and not path.is_symlink(), 'CLI evidence must be a regular file')
    try:
        evidence_bytes = path.read_bytes()
        evidence = json.loads(evidence_bytes)
        artifact = evidence['artifacts']['system-helper']
        commit = evidence['sourceCommit']
        require(artifact['sourceCommit'] == commit, 'CLI source identities disagree')
        source_tree = verified_cli_source(commit, source, repo)
        require(artifact['platform'] == CLI_TARGETS[target][0], 'CLI artifact platform differs')
        archive = Path(artifact['archive'])
        if not archive.is_absolute():
            archive = path.parent / archive
        require(archive.is_file() and not archive.is_symlink(), 'CLI archive must be a regular file')
        require(hexadecimal(artifact['sha256'], 64) and type(artifact['bytes']) is int
                and artifact['bytes'] > 0, 'Invalid CLI archive identity')
        require(sha(archive) == artifact['sha256'] and archive.stat().st_size == artifact['bytes'],
                'CLI archive identity differs from provenance')
        members = set(artifact['members'])
        licensed_source = subprocess.check_output(
            ['git', 'ls-tree', '--name-only', commit, '--', 'LICENSE'], cwd=repo).strip()
        libraries = members & CLI_LIBRARIES.get(target, set())
        expected_members = CLI_BINARIES | libraries | ({'LICENSE'} if licensed_source else set())
        require(members == expected_members, 'CLI provenance members differ')
        if 'LICENSE' in members:
            license_bytes = subprocess.check_output(['git', 'show', commit + ':LICENSE'], cwd=repo)
            require(artifact['members']['LICENSE'] == {
                'sha256': hashlib.sha256(license_bytes).hexdigest(), 'bytes': len(license_bytes)},
                'CLI license differs from its source commit')
        with tarfile.open(archive, 'r:gz') as tar:
            seen, seen_directories = set(), set()
            directories = {str(parent) for name in members for parent in Path(name).parents
                           if str(parent) != '.'}
            for member in tar.getmembers():
                name = member.name
                if member.isdir():
                    directory = name.removesuffix('/')
                    require(directory in directories and name in {directory, directory + '/'}
                            and directory not in seen_directories and not member.mode & 0o7000,
                            'Unsafe, duplicate or undeclared CLI archive directory')
                    seen_directories.add(directory)
                    continue
                require(name in members and name not in seen and member.isfile()
                        and (name not in CLI_BINARIES or member.mode & 0o111) and not member.mode & 0o7000,
                        'Unsafe, duplicate, extra or nonexecutable CLI archive member')
                seen.add(name)
                identity = artifact['members'][name]
                require(hexadecimal(identity['sha256'], 64) and type(identity['bytes']) is int
                        and member.size == identity['bytes'], 'Invalid CLI member identity')
                with tar.extractfile(member) as stream:
                    header = (verify_cli_binary(stream, target) if name in CLI_BINARIES
                              else verify_cli_library(stream, target) if name in libraries else b'')
                    digest = hashlib.sha256(header)
                    for chunk in iter(lambda: stream.read(1024 * 1024), b''):
                        digest.update(chunk)
                require(digest.hexdigest() == identity['sha256'], 'CLI member hash differs')
            require(seen == members, 'CLI archive members are missing')
        published = {key: artifact[key] for key in ('sha256', 'bytes', 'sourceCommit', 'platform', 'members')}
        if 'assembledConsumerQualified' in artifact:
            require(type(artifact['assembledConsumerQualified']) is bool, 'Invalid CLI consumer evidence')
            published['assembledConsumerQualified'] = artifact['assembledConsumerQualified']
        return {'archive': archive, 'sourceCommit': commit, 'sourceTree': source_tree,
                'evidenceSha256': hashlib.sha256(evidence_bytes).hexdigest(), 'artifact': published}
    except (KeyError, TypeError, OSError, json.JSONDecodeError, tarfile.TarError) as error:
        raise ValueError('Malformed CLI archive provenance or archive') from error


def load_cli_overrides(values, source, repo=ROOT):
    overrides = {}
    for value in values:
        require('=' in value, 'CLI archive override requires TARGET=PRODUCTION-EVIDENCE.json')
        target, path = value.split('=', 1)
        require(target not in overrides, 'Duplicate CLI archive override target')
        overrides[target] = verify_cli_override(target, path, source, repo)
    return overrides


def apply_cli_overrides(defaults, overrides, out, version):
    result = {target: dict(value) for target, value in defaults.items()}
    for target, verified in overrides.items():
        asset = f'system-{version}-{target}.tar.gz'
        provenance_asset = f'system-{version}-{target}-cli-provenance.json'
        destination, provenance_path = out / asset, out / provenance_asset
        require(not destination.is_symlink() and not provenance_path.is_symlink(), 'CLI output must not be a symlink')
        provenance = {key: value for key, value in verified.items() if key != 'archive'}
        provenance['schemaVersion'] = 1
        provenance['rustTarget'] = target
        provenance['artifact'] = {**provenance['artifact'], 'archive': asset}
        encoded = json.dumps(provenance, indent=2, sort_keys=True) + '\n'
        require(not provenance_path.exists() or provenance_path.read_text() == encoded,
                'Conflicting CLI output provenance')
        # Catalog defaults may already have populated this CLI name. Only this separate
        # bootstrap copy changes; native catalog artifact archives are never modified.
        copy_archive(verified['archive'], destination, preserve_mode=False)
        require(sha(destination) == verified['artifact']['sha256']
                and destination.stat().st_size == verified['artifact']['bytes'],
                'CLI archive changed during assembly')
        provenance_path.write_text(encoded)
        result[target] = {'asset': asset, 'sourceCommit': verified['sourceCommit'], 'provenance': provenance_asset}
    return result


def package_native_catalogs(catalog_inputs, out, version, overridden_targets=()):
    native_catalogs = {}
    cli_archives = {}
    assert catalog_inputs, 'The default native installation requires a qualified native catalog'
    for catalog_input in catalog_inputs:
        scope, catalog_path = catalog_input.split('=', 1)
        catalog_path = Path(catalog_path).resolve()
        original_bytes = catalog_path.read_bytes()
        catalog = json.loads(original_bytes)
        original_catalog = copy.deepcopy(catalog)
        assert catalog['schemaVersion'] == 1 and catalog['completeSystem'] is True, 'Native catalog is not a qualified complete System'
        profile = catalog['profile']
        platforms = {artifact['platform']['os'] + '-' + artifact['platform']['architecture'] for artifact in profile['artifacts'].values()}
        assert len(platforms) == 1, 'Native catalog mixes host platforms'
        platform_key = platforms.pop()
        assert scope in ('standalone', 'local') and platform_key in ('darwin-arm64', 'darwin-x86_64', 'linux-arm64', 'linux-x86_64'), 'Unsupported native catalog identity'
        key = scope + '/' + platform_key
        assert key not in native_catalogs, 'Duplicate native catalog'
        for name, artifact in profile['artifacts'].items():
            assert name and all(c.isalnum() or c in '_-' for c in name), 'Invalid native artifact name'
            archive_path = Path(artifact['archive'])
            assert not archive_path.is_absolute() and '..' not in archive_path.parts, 'Unsafe native archive path'
            archive = catalog_path.parent / archive_path
            assert archive.is_file() and not archive.is_symlink(), 'Native archive must be a regular file'
            assert sha(archive) == artifact['sha256'] and archive.stat().st_size == artifact['bytes'], 'Native archive identity differs from catalog'
            if name == 'system-helper' and platform_key in ('linux-arm64', 'linux-x86_64'):
                # The qualified helper archive already contains the complete Linux CLI.
                # Publish those exact bytes as the normal bootstrap asset as well.
                cli_platform = {'linux-arm64': 'aarch64-unknown-linux-gnu', 'linux-x86_64': 'x86_64-unknown-linux-gnu'}[platform_key]
                with tarfile.open(archive) as helper:
                    for binary in ('system',):
                        member = helper.getmember('bin/' + binary)
                        assert member.isfile() and member.mode & 0o111, 'Native CLI binary is missing or not executable'
                        with helper.extractfile(member) as stream:
                            header = stream.read(20)
                        assert header[:6] == b'\x7fELF\x02\x01' and struct.unpack('<H', header[18:20])[0] == (183 if platform_key == 'linux-arm64' else 62), 'Native CLI platform differs from its catalog'
                cli_asset = f'system-{version}-{cli_platform}.tar.gz'
                if cli_platform in overridden_targets:
                    pass  # Explicit verified CLI input is applied after catalog default collection.
                elif (out / cli_asset).exists():
                    assert sha(out / cli_asset) == artifact['sha256'], 'Native CLI platform archives disagree'
                else:
                    copy_archive(archive, out / cli_asset)
                cli_archives[cli_platform] = {'asset': cli_asset, 'sourceCommit': artifact['sourceCommit']}
            asset = f'system-native-{scope}-{platform_key}-{name}-{artifact["sha256"][:16]}.tar.gz'
            # Published native catalogs retain the historical PostgreSQL filename.
            # Its component key is canonical; changing signed artifact names is not.
            postgres_alias = f'system-native-{scope}-{platform_key}-postgresql-{artifact["sha256"][:16]}.tar.gz'
            if name == 'postgres' and artifact['archive'] == postgres_alias:
                asset = postgres_alias
            if (out / asset).exists():
                assert sha(out / asset) == artifact['sha256'], 'Native asset name collision'
            else:
                copy_archive(archive, out / asset)
            artifact['archive'] = asset
        asset = f'system-native-{scope}-{platform_key}.json'
        encoded = (original_bytes if catalog == original_catalog else
                   (json.dumps(catalog, indent=2, sort_keys=True) + '\n').encode())
        (out / asset).write_bytes(encoded)
        native_catalogs[key] = {'asset': asset, 'sha256': sha(out / asset)}
    return native_catalogs, cli_archives



def release_metadata(root, version=None):
    metadata = json.loads((root / 'distribution/release.json').read_text())
    selected = metadata['version'] if version is None else version
    require(isinstance(selected, str) and len(selected) <= 128 and re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?', selected),
            'Explicit distribution version must be a release identifier')
    return {**metadata, 'version': selected}


def application_source(root, expected=None):
    root = Path(root).resolve()
    require(not run('git', 'status', '--porcelain', cwd=root),
            'Application source must be a clean committed checkout')
    commit = run('git', 'rev-parse', 'HEAD', cwd=root)
    require(expected is None or hexadecimal(expected, 40) and commit == expected,
            'Application source differs from the selected commit')
    return root, {'commit': commit, 'tree': run('git', 'rev-parse', 'HEAD^{tree}', cwd=root)}


def local_cli_target():
    machine = host_platform.machine().lower()
    system = host_platform.system()
    targets = {('Darwin', 'arm64'): 'aarch64-apple-darwin',
               ('Darwin', 'x86_64'): 'x86_64-apple-darwin',
               ('Linux', 'aarch64'): 'aarch64-unknown-linux-gnu',
               ('Linux', 'arm64'): 'aarch64-unknown-linux-gnu',
               ('Linux', 'x86_64'): 'x86_64-unknown-linux-gnu'}
    require((system, machine) in targets, 'Unsupported reusable CLI host')
    return targets[system, machine]


def stage_reused_cli(target, overrides, directory):
    require(target == local_cli_target(), 'Reusable CLI must match the packaging host')
    require(target in overrides, 'Reusable CLI requires verified --cli-archive evidence')
    verified = overrides[target]
    binary = directory / 'system'
    with tarfile.open(verified['archive'], 'r:gz') as archive:
        member = archive.getmember('bin/system')
        require(member.isfile(), 'Reusable CLI is not a regular executable')
        with archive.extractfile(member) as source, binary.open('xb') as destination:
            shutil.copyfileobj(source, destination)
    binary.chmod(0o700)
    require(sha(binary) == verified['artifact']['members']['bin/system']['sha256'],
            'Reusable CLI changed after verification')
    return binary


def export_resources(binary, out, version, root=ROOT):
    resources = out / 'resources'
    subprocess.run([str(binary), 'resources', 'export', str(resources)], cwd='/tmp', check=True)
    shutil.copytree(root / 'distribution/catalogs', resources / 'catalogs')
    for name in ('stack.example.json', 'images.lock.example.json'):
        shutil.copy(root / 'distribution' / name, resources / name)
    for name in ('clickhouse', 'clickstack'):
        shutil.copytree(root / 'signals/charts' / name, resources / 'helm' / name)
    with tarfile.open(out / f'system-{version}-resources.tar.gz', 'w:gz') as archive:
        archive.add(root / 'LICENSE', arcname='LICENSE')
        archive.add(resources, arcname='resources')
    shutil.rmtree(resources)


def studio_archive(destination, binary, source_commit, app_root, license_path):
    """Studio's native archive. Its compile no longer embeds the source commit, so the
    archive names it in bin/studio.revision, which Studio reads beside its executable."""
    require(hexadecimal(source_commit, 40), 'Invalid qualified Studio source commit')
    revision = (source_commit + '\n').encode()
    with tarfile.open(destination, 'w:gz') as archive:
        archive.add(license_path, arcname='LICENSE')
        archive.add(Path(binary).resolve(), arcname='bin/studio')
        member = tarfile.TarInfo('bin/studio.revision')
        member.size, member.mode = len(revision), 0o644
        archive.addfile(member, io.BytesIO(revision))
        archive.add(app_root / 'apps/studio/web/dist', arcname='web')
        archive.add(app_root / 'apps/studio/server/crates/studio-db/migrations', arcname='migrations')


def agent_scope(profile):
    """Map the packaged execution profile to its public installation scope."""
    require(profile in ('local', 'studio'), 'Unsupported Agent execution profile')
    return 'standalone' if profile == 'studio' else profile


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output', required=True)
    parser.add_argument('--version', help='Distribution identity only; never rewrites component versions')
    parser.add_argument('--application-source', type=Path, default=ROOT, help='Clean checkout owning the selected agent and Studio source')
    parser.add_argument('--application-commit', help='Exact expected application checkout commit')
    parser.add_argument('--reuse-cli', choices=tuple(CLI_TARGETS), help='Use this verified --cli-archive for packaging; do not compile the CLI')
    parser.add_argument('--images', required=True, help='Qualified image/source identity manifest, without credentials')
    parser.add_argument('--agent-package', required=True, action='append', help='Qualified native archive for each execution profile, built from this clean source commit')
    parser.add_argument('--image-archive', action='append', default=[], help='Qualified changed image archive, retained for reproducible local installation')
    parser.add_argument('--studio-binary', required=True, help='Qualified native Studio backend for existing local installation')
    parser.add_argument('--studio-source-repo', required=True, help='Signals checkout containing the qualified Studio starter source commit')
    parser.add_argument('--cli-archive', action='append', default=[], help='Verified TARGET=/path/production-evidence.json CLI override; does not alter Native catalogs')
    parser.add_argument('--native-catalog', action='append', default=[], help='Qualified scope=/path/catalog.json and adjacent verified native archives')
    parser.add_argument('--include-runtime-images', action='store_true', help='Bundle every pinned runtime image for a fresh offline installation')
    args = parser.parse_args()
    assert not run('git', 'status', '--porcelain'), 'Commit the integrated candidate before packaging'
    source = run('git', 'rev-parse', 'HEAD')
    cli_overrides = load_cli_overrides(args.cli_archive, source, ROOT)
    metadata = release_metadata(ROOT, args.version)
    app_root, app_identity = application_source(args.application_source, args.application_commit)
    images = json.loads(Path(args.images).read_text())
    for name, image in images['images'].items():
        assert '@sha256:' in image['image'] and len(image['image'].rsplit('@sha256:', 1)[1]) == 64, f'Unpinned {name}'
    out = Path(args.output).resolve()
    out.mkdir(parents=True, exist_ok=False)
    if args.reuse_cli:
        platform = args.reuse_cli
        with tempfile.TemporaryDirectory(prefix='system-distribution-cli-') as temporary:
            binary = stage_reused_cli(platform, cli_overrides, Path(temporary))
            export_resources(binary, out, metadata['version'])
        cli = out / f'system-{metadata["version"]}-{platform}.tar.gz'
        copy_archive(cli_overrides[platform]['archive'], cli)
        cli_source = cli_overrides[platform]['sourceCommit']
    else:
        subprocess.run(['cargo', 'build', '--locked', '--release', '--bin', 'system'], cwd=ROOT, check=True)
        target = Path(os.environ.get('CARGO_TARGET_DIR', ROOT / 'target')) / 'release'
        platform = run('rustc', '-vV').split('host: ')[1].splitlines()[0]
        cli = out / f'system-{metadata["version"]}-{platform}.tar.gz'
        with tarfile.open(cli, 'w:gz') as archive:
            archive.add(ROOT / 'LICENSE', arcname='LICENSE')
            archive.add(target / 'system', arcname='bin/system')
        cli_source = source
        export_resources(target / 'system', out, metadata['version'])
    native_packages = {}
    for package in args.agent_package:
        agent = Path(package).resolve()
        with tempfile.TemporaryDirectory(prefix='system-distribution-verify-') as temporary:
            with tarfile.open(agent) as archive:
                for member in archive.getmembers():
                    path = Path(member.name)
                    assert not path.is_absolute() and '..' not in path.parts and (member.isdir() or member.isfile()), 'Unsafe native archive member'
                archive.extractall(temporary)
            roots = list(Path(temporary).iterdir())
            assert len(roots) == 1 and roots[0].is_dir(), 'Native archive must have one application root'
            subprocess.run(['python3', str(app_root / 'apps/agent/scripts/native_package.py'), 'verify', '--package', str(roots[0])], cwd='/tmp', check=True)
            native = json.loads((roots[0] / 'manifest.json').read_text())
        assert not native['source']['dirty'], 'Native package source is not reviewed clean source'
        require(native['source']['gitCommit'] == app_identity['commit'], 'Agent package differs from selected application commit')
        # Unchanged applications retain their qualified artifacts and exact identities.
        # Compare actual authored content, rather than invent an equivalent deployment.
        spec = importlib.util.spec_from_file_location('native_package', app_root / 'apps/agent/scripts/native_package.py')
        native_verifier = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(native_verifier)
        assert native['source']['files'] == native_verifier.source_files(app_root / 'apps/agent'), 'Native package authored source differs from the distribution'
        profile = native['build']['execution']['profile']
        scope = agent_scope(profile)
        assert scope not in native_packages, 'Duplicate native execution profile'
        name = agent.name.replace('-' + native['platform']['rustTarget'], '-' + profile + '-' + native['platform']['rustTarget'])
        copy_archive(agent, out / name)
        native_packages[scope] = {'asset': name, **native['artifacts'], 'execution': native['build']['execution'], 'sourceRevision': native['application']['revision'], 'sourceCommit': native['source']['gitCommit'], 'adamSdk': native['adamSdk']}
    for image_archive in args.image_archive:
        archive = Path(image_archive).resolve()
        assert archive.is_file(), 'Missing changed image archive'
        copy_archive(archive, out / archive.name)
    image_archives = []
    if args.include_runtime_images:
        for image_id in sorted({image['imageId'] for image in images['images'].values()}):
            assert image_id.startswith('sha256:') and len(image_id) == 71, 'Invalid runtime image identity'
            inspected = json.loads(run('docker', 'image', 'inspect', image_id))[0]
            assert inspected['Id'] == image_id and inspected['Architecture'] == 'arm64', 'Runtime image identity/platform differs'
            asset = f'system-{metadata["version"]}-image-{image_id[7:23]}.tar.gz'
            # Explicitly supplied qualified archives can be reused across distributions.
            if not (out / asset).exists():
                with (out / asset).open('wb') as output:
                    save = subprocess.Popen(['docker', 'image', 'save', image_id], stdout=subprocess.PIPE)
                    gzip = subprocess.Popen(['gzip', '-c'], stdin=save.stdout, stdout=output)
                    save.stdout.close()
                    assert gzip.wait() == 0 and save.wait() == 0, 'Image export failed'
            assert (out / asset).stat().st_size < 2_000_000_000, 'Runtime image archive exceeds release asset limit'
            image_archives.append({'asset': asset, 'imageIds': [image_id]})
    bootstrap = images.get('bootstrapSources', {}).get('standalone')
    if bootstrap is not None:
        assert bootstrap['repository'] == 'gethamster/signals', 'Invalid Studio bootstrap source owner'
        studio_source = bootstrap['sourceCommit']
        source_image = bootstrap['sourceImageId']
    else:
        studio_source = images['images']['standalone/core/signals']['sourceCommit']
        source_image = images['images']['standalone/core/signals']['imageId']
    assert source_image.startswith('sha256:') and len(source_image) == 71, 'Invalid bootstrap image identity'
    assert run('docker', 'image', 'inspect', '--format', '{{ index .Config.Labels "org.opencontainers.image.revision" }}', source_image) == studio_source, 'Signals bootstrap source differs from its qualified upstream image'
    assert len(studio_source) == 40 and all(c in '0123456789abcdef' for c in studio_source), 'Invalid qualified Signals source commit'
    bootstrap_asset = f'system-{metadata["version"]}-studio-source.tar.gz'
    subprocess.run(['git', '-C', str(Path(args.studio_source_repo).resolve()), 'archive', '--format=tar.gz', '--output', str(out / bootstrap_asset), studio_source], check=True)
    bootstrap_sources = {'standalone': {'asset': bootstrap_asset, 'repository': 'gethamster/signals', 'sourceCommit': studio_source}}
    studio_source = images['images']['studio']['sourceCommit']
    assert not run('git', 'diff', studio_source, app_identity['commit'], '--', 'apps/studio', cwd=app_root), 'Qualified Studio authored source differs from this distribution'
    studio = out / f'studio-{metadata["version"]}-{platform}.tar.gz'
    studio_archive(studio, args.studio_binary, studio_source, app_root, ROOT / 'LICENSE')
    native_catalogs, catalog_clis = package_native_catalogs(args.native_catalog, out, metadata['version'], cli_overrides)
    cli_archives = {platform: {'asset': cli.name, 'sourceCommit': cli_source}, **catalog_clis}
    # Apply explicit platform CLI inputs after all catalog defaults.
    cli_archives = apply_cli_overrides(cli_archives, cli_overrides, out, metadata['version'])
    host_platforms = {
        'aarch64-apple-darwin': 'darwin-arm64', 'x86_64-apple-darwin': 'darwin-x86_64',
        'aarch64-unknown-linux-gnu': 'linux-arm64', 'x86_64-unknown-linux-gnu': 'linux-x86_64',
        'aarch64-unknown-linux-musl': 'linux-arm64', 'x86_64-unknown-linux-musl': 'linux-x86_64',
    }
    assert platform in host_platforms, 'Unsupported native CLI host'
    assert 'local/' + host_platforms[platform] in native_catalogs, 'Missing default native host catalog'
    manifest = {**images, 'schemaVersion': 1, 'version': metadata['version'], 'repository': metadata['repository'], 'sourceCommit': source, 'cliPlatforms': cli_archives,
                'sourceTree': run('git', 'rev-parse', 'HEAD^{tree}'), 'applicationSource': app_identity, 'platform': platform, 'nativeCatalogs': native_catalogs,
                'applications': {'studio': {'asset': studio.name, 'sourceCommit': studio_source, 'binarySha256': sha(Path(args.studio_binary))},
                                 'agent': native_packages}, 'imageArchives': image_archives, 'bootstrapSources': bootstrap_sources,
                'assets': {f.name: {'sha256': sha(f), 'bytes': f.stat().st_size} for f in sorted(out.iterdir()) if f.is_file()}}
    (out / 'distribution-manifest.json').write_text(json.dumps(manifest, indent=2, sort_keys=True) + '\n')
    print(json.dumps({'version': metadata['version'], 'source': source, 'assets': sorted(manifest['assets'])}))


if __name__ == '__main__':
    main()
