#!/usr/bin/env python3
"""Assemble a private System release from a clean, reviewed source commit."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile

ROOT = Path(__file__).resolve().parent.parent

def run(*args, cwd=ROOT):
    return subprocess.check_output(args, cwd=cwd, text=True).strip()

def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--output', required=True)
parser.add_argument('--images', required=True, help='Qualified image/source identity manifest, without credentials')
parser.add_argument('--agent-package', required=True, action='append', help='Qualified native archive for each execution profile, built from this clean source commit')
parser.add_argument('--image-archive', action='append', default=[], help='Qualified changed image archive, retained for reproducible local installation')
parser.add_argument('--studio-binary', required=True, help='Qualified native Studio backend for existing local installation')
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
    assert native['source']['gitCommit'] == source and not native['source']['dirty'], 'Native package source differs from integrated commit'
    profile = native['build']['execution']['profile']
    assert profile not in native_packages, 'Duplicate native execution profile'
    name = agent.name.replace('-' + native['platform']['rustTarget'], '-' + profile + '-' + native['platform']['rustTarget'])
    shutil.copy(agent, out / name)
    native_packages[profile] = {'asset': name, **native['artifacts'], 'execution': native['build']['execution'], 'sourceRevision': native['application']['revision'], 'adamSdk': native['adamSdk']}
for image_archive in args.image_archive:
    archive = Path(image_archive).resolve()
    assert archive.is_file(), 'Missing changed image archive'
    shutil.copy(archive, out / archive.name)
studio = out / f'studio-{metadata["version"]}-{platform}.tar.gz'
with tarfile.open(studio, 'w:gz') as archive:
    archive.add(Path(args.studio_binary).resolve(), arcname='bin/foundry')
    archive.add(ROOT / 'apps/studio/web/dist', arcname='web')
    archive.add(ROOT / 'apps/studio/server/migrations', arcname='migrations')
manifest = {'schemaVersion': 1, 'version': metadata['version'], 'repository': metadata['repository'], 'sourceCommit': source,
            'sourceTree': run('git', 'rev-parse', 'HEAD^{tree}'), 'platform': platform,
            'applications': {'studio': json.loads((ROOT / 'apps/studio/source-import.json').read_text())['sourceCommit'],
                             'agent': native_packages}, **images,
            'assets': {f.name: {'sha256': sha(f), 'bytes': f.stat().st_size} for f in sorted(out.iterdir()) if f.is_file()}}
(out / 'distribution-manifest.json').write_text(json.dumps(manifest, indent=2, sort_keys=True) + '\n')
print(json.dumps({'version': metadata['version'], 'source': source, 'assets': sorted(manifest['assets'])}))
