#!/usr/bin/env python3
"""Assemble a private System release from a clean, reviewed source commit."""
import argparse
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
import struct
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

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--output', required=True)
parser.add_argument('--images', required=True, help='Qualified image/source identity manifest, without credentials')
parser.add_argument('--agent-package', required=True, action='append', help='Qualified native archive for each execution profile, built from this clean source commit')
parser.add_argument('--image-archive', action='append', default=[], help='Qualified changed image archive, retained for reproducible local installation')
parser.add_argument('--studio-binary', required=True, help='Qualified native Studio backend for existing local installation')
parser.add_argument('--foundry-source-repo', required=True, help='Signals checkout containing the qualified Foundry starter source commit')
parser.add_argument('--native-catalog', action='append', default=[], help='Qualified scope=/path/catalog.json and adjacent verified native archives')
parser.add_argument('--include-runtime-images', action='store_true', help='Bundle every pinned runtime image for a fresh offline installation')
args = parser.parse_args()
assert not run('git', 'status', '--porcelain'), 'Commit the integrated candidate before packaging'
source = run('git', 'rev-parse', 'HEAD')
metadata = json.loads((ROOT / 'distribution/release.json').read_text())
images = json.loads(Path(args.images).read_text())
for name, image in images['images'].items():
    assert '@sha256:' in image['image'] and len(image['image'].rsplit('@sha256:', 1)[1]) == 64, f'Unpinned {name}'
out = Path(args.output).resolve()
out.mkdir(parents=True, exist_ok=False)
subprocess.run(['cargo', 'build', '--locked', '--release', '--bin', 'system', '--bin', 'system-worker', '--bin', 'system-admission'], cwd=ROOT, check=True)
target = Path(os.environ.get('CARGO_TARGET_DIR', ROOT / 'target')) / 'release'
platform = run('rustc', '-vV').split('host: ')[1].splitlines()[0]
cli = out / f'system-{metadata["version"]}-{platform}.tar.gz'
with tarfile.open(cli, 'w:gz') as archive:
    for name in ('system', 'system-worker', 'system-admission'):
        archive.add(target / name, arcname=f'bin/{name}')
resources = out / 'resources'
subprocess.run([str(target / 'system'), 'resources', 'export', str(resources)], cwd='/tmp', check=True)
shutil.copytree(ROOT / 'distribution/catalogs', resources / 'catalogs')
for name in ('stack.example.json', 'images.lock.example.json'):
    shutil.copy(ROOT / 'distribution' / name, resources / name)
for name in ('clickhouse', 'clickstack'):
    shutil.copytree(ROOT / 'signals/charts' / name, resources / 'helm' / name)
bundle = out / f'system-{metadata["version"]}-resources.tar.gz'
with tarfile.open(bundle, 'w:gz') as archive:
    archive.add(resources, arcname='resources')
shutil.rmtree(resources)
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
        subprocess.run(['python3', str(ROOT / 'apps/agent/scripts/native_package.py'), 'verify', '--package', str(roots[0])], cwd='/tmp', check=True)
        native = json.loads((roots[0] / 'manifest.json').read_text())
    assert not native['source']['dirty'], 'Native package source is not reviewed clean source'
    # Unchanged applications retain their qualified artifacts and exact identities.
    # Compare actual authored content, rather than invent an equivalent deployment.
    spec = importlib.util.spec_from_file_location('native_package', ROOT / 'apps/agent/scripts/native_package.py')
    native_verifier = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(native_verifier)
    assert native['source']['files'] == native_verifier.source_files(ROOT / 'apps/agent'), 'Native package authored source differs from the distribution'
    profile = native['build']['execution']['profile']
    assert profile not in native_packages, 'Duplicate native execution profile'
    name = agent.name.replace('-' + native['platform']['rustTarget'], '-' + profile + '-' + native['platform']['rustTarget'])
    shutil.copy(agent, out / name)
    native_packages[profile] = {'asset': name, **native['artifacts'], 'execution': native['build']['execution'], 'sourceRevision': native['application']['revision'], 'sourceCommit': native['source']['gitCommit'], 'adamSdk': native['adamSdk']}
for image_archive in args.image_archive:
    archive = Path(image_archive).resolve()
    assert archive.is_file(), 'Missing changed image archive'
    shutil.copy(archive, out / archive.name)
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
bootstrap = images.get('bootstrapSources', {}).get('foundry')
if bootstrap is not None:
    assert bootstrap['repository'] == 'gethamster/signals', 'Invalid Foundry bootstrap source owner'
    foundry_source = bootstrap['sourceCommit']
    source_image = bootstrap['sourceImageId']
else:
    foundry_source = images['images']['foundry/core/signals']['sourceCommit']
    source_image = images['images']['foundry/core/signals']['imageId']
assert source_image.startswith('sha256:') and len(source_image) == 71, 'Invalid bootstrap image identity'
assert run('docker', 'image', 'inspect', '--format', '{{ index .Config.Labels "org.opencontainers.image.revision" }}', source_image) == foundry_source, 'Signals bootstrap source differs from its qualified upstream image'
assert len(foundry_source) == 40 and all(c in '0123456789abcdef' for c in foundry_source), 'Invalid qualified Signals source commit'
bootstrap_asset = f'system-{metadata["version"]}-foundry-source.tar.gz'
subprocess.run(['git', '-C', str(Path(args.foundry_source_repo).resolve()), 'archive', '--format=tar.gz', '--output', str(out / bootstrap_asset), foundry_source], check=True)
bootstrap_sources = {'foundry': {'asset': bootstrap_asset, 'repository': 'gethamster/signals', 'sourceCommit': foundry_source}}
studio_source = images['images']['studio']['sourceCommit']
assert not run('git', 'diff', studio_source, 'HEAD', '--', 'apps/studio'), 'Qualified Studio authored source differs from this distribution'
studio = out / f'studio-{metadata["version"]}-{platform}.tar.gz'
with tarfile.open(studio, 'w:gz') as archive:
    archive.add(Path(args.studio_binary).resolve(), arcname='bin/foundry')
    archive.add(ROOT / 'apps/studio/web/dist', arcname='web')
    archive.add(ROOT / 'apps/studio/server/migrations', arcname='migrations')
native_catalogs = {}
cli_archives = {platform: {'asset': cli.name, 'sourceCommit': source}}
assert args.native_catalog, 'The default native installation requires a qualified native catalog'
for catalog_input in args.native_catalog:
    scope, catalog_path = catalog_input.split('=', 1)
    catalog_path = Path(catalog_path).resolve()
    catalog = json.loads(catalog_path.read_text())
    assert catalog['schemaVersion'] == 1 and catalog['completeSystem'] is True, 'Native catalog is not a qualified complete System'
    profile = catalog['profile']
    platforms = {artifact['platform']['os'] + '-' + artifact['platform']['architecture'] for artifact in profile['artifacts'].values()}
    assert len(platforms) == 1, 'Native catalog mixes host platforms'
    platform_key = platforms.pop()
    assert scope in ('foundry', 'local') and platform_key in ('darwin-arm64', 'darwin-x86_64', 'linux-arm64', 'linux-x86_64'), 'Unsupported native catalog identity'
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
                for binary in ('system', 'system-worker', 'system-admission'):
                    member = helper.getmember('bin/' + binary)
                    assert member.isfile() and member.mode & 0o111, 'Native CLI binary is missing or not executable'
                    with helper.extractfile(member) as stream:
                        header = stream.read(20)
                    assert header[:6] == b'\x7fELF\x02\x01' and struct.unpack('<H', header[18:20])[0] == (183 if platform_key == 'linux-arm64' else 62), 'Native CLI platform differs from its catalog'
            cli_asset = f'system-{metadata["version"]}-{cli_platform}.tar.gz'
            if (out / cli_asset).exists():
                assert sha(out / cli_asset) == artifact['sha256'], 'Native CLI platform archives disagree'
            else:
                shutil.copy(archive, out / cli_asset)
            cli_archives[cli_platform] = {'asset': cli_asset, 'sourceCommit': artifact['sourceCommit']}
        asset = f'system-native-{scope}-{platform_key}-{name}-{artifact["sha256"][:16]}.tar.gz'
        if (out / asset).exists():
            assert sha(out / asset) == artifact['sha256'], 'Native asset name collision'
        else:
            shutil.copy(archive, out / asset)
        artifact['archive'] = asset
    asset = f'system-native-{scope}-{platform_key}.json'
    (out / asset).write_text(json.dumps(catalog, indent=2, sort_keys=True) + '\n')
    native_catalogs[key] = {'asset': asset, 'sha256': sha(out / asset)}
host_platforms = {
    'aarch64-apple-darwin': 'darwin-arm64', 'x86_64-apple-darwin': 'darwin-x86_64',
    'aarch64-unknown-linux-gnu': 'linux-arm64', 'x86_64-unknown-linux-gnu': 'linux-x86_64',
    'aarch64-unknown-linux-musl': 'linux-arm64', 'x86_64-unknown-linux-musl': 'linux-x86_64',
}
assert platform in host_platforms, 'Unsupported native CLI host'
assert 'local/' + host_platforms[platform] in native_catalogs, 'Missing default native host catalog'
manifest = {'schemaVersion': 1, 'version': metadata['version'], 'repository': metadata['repository'], 'sourceCommit': source, 'cliPlatforms': cli_archives,
            'sourceTree': run('git', 'rev-parse', 'HEAD^{tree}'), 'platform': platform, 'nativeCatalogs': native_catalogs,
            'applications': {'studio': {'asset': studio.name, 'sourceCommit': studio_source, 'binarySha256': sha(Path(args.studio_binary)), 'importedSourceCommit': json.loads((ROOT / 'apps/studio/source-import.json').read_text())['sourceCommit']},
                             'agent': native_packages}, **images, 'imageArchives': image_archives, 'bootstrapSources': bootstrap_sources,
            'assets': {f.name: {'sha256': sha(f), 'bytes': f.stat().st_size} for f in sorted(out.iterdir()) if f.is_file()}}
(out / 'distribution-manifest.json').write_text(json.dumps(manifest, indent=2, sort_keys=True) + '\n')
print(json.dumps({'version': metadata['version'], 'source': source, 'assets': sorted(manifest['assets'])}))
