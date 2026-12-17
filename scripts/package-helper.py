#!/usr/bin/env python3
"""Package an already-built System helper without recompiling it."""
import argparse
import gzip
import hashlib
import json
from pathlib import Path
import subprocess
import tarfile


ROOT = Path(__file__).resolve().parents[1]


def check_reader(fingerprint, distribution):
    """Both native builders must ship the same trust set as the public bootstrap."""
    # Rotate readers first. Add the new key to the installer and helper while
    # retaining the old key. Publish both readers on every supported track,
    # switch the catalog signer, then retire the old key in a later release.
    active = (distribution / 'native/release-active-public-key.pem').read_bytes()
    bundle = (distribution / 'native/release-public-key.pem').read_bytes()
    installer = (distribution / 'install.sh').read_bytes()
    bootstrap = installer.partition(b"""cat >"$WORK/release-public-key.pem" <<'EOF'\n""")[2].partition(b'\nEOF\n')[0]
    if not active.strip() or active not in bundle or bootstrap != active.rstrip(b'\n'):
        raise ValueError('The installer and helper trust different release keys. Align their active keys before building.')
    if fingerprint != hashlib.sha384(bundle).hexdigest():
        raise ValueError('The helper lacks the current release trust bundle. Rebuild it before packaging.')


def package(binary, platform, output):
    if platform not in ('darwin-arm64', 'linux-amd64', 'linux-arm64') or not binary.is_file() or binary.is_symlink():
        raise ValueError('A built helper and supported platform are required')
    fingerprint = subprocess.check_output([binary.resolve(), '--release-trust-sha384'], text=True, timeout=30)
    check_reader(fingerprint.strip(), ROOT / 'distribution')
    metadata = json.loads(subprocess.check_output(['cargo', 'metadata', '--offline', '--locked', '--no-deps', '--format-version', '1'], cwd=ROOT))
    version = next(p['version'] for p in metadata['packages'] if p['name'] == 'system-setup')
    output.mkdir(parents=True, exist_ok=True)
    archive = output / ('system-helper-' + platform + '.tar.gz')
    with archive.open('xb') as raw, gzip.GzipFile(fileobj=raw, mode='wb', filename='', mtime=0) as compressed, tarfile.open(fileobj=compressed, mode='w') as bundle:
        for name, source, mode in [('bin/system', binary, 0o755), ('LICENSE', ROOT / 'LICENSE', 0o644)]:
            info = tarfile.TarInfo(name)
            info.size = source.stat().st_size
            info.mode = mode
            info.mtime = 0
            with source.open('rb') as content:
                bundle.addfile(info, content)
    hasher = hashlib.sha256()
    with archive.open('rb') as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b''):
            hasher.update(chunk)
    digest = hasher.hexdigest()
    (output / (archive.name + '.sha256')).write_text(digest + '  ' + archive.name + '\n')
    (output / 'component.json').write_text(json.dumps({'schema_version': 1, 'component': 'system-helper', 'version': version, 'platform': platform, 'archive': archive.name, 'sha256': digest, 'bytes': archive.stat().st_size}, sort_keys=True) + '\n')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, required=True)
    parser.add_argument('--platform', required=True)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    package(args.binary, args.platform, args.output)
