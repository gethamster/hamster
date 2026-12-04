#!/usr/bin/env python3
"""Package an already-built local sandbox access service without recompiling it.

The archive holds exactly the Mac local-sandbox-access payload that
native-local-darwin-build.py stages (bin/system-sandbox-access and LICENSE), so
the Mac developer-preview publisher can make it a point as it is.
"""
import argparse
import gzip
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tarfile

PLATFORMS = ('darwin-arm64',)
MANIFEST = 'packages/sandbox-access/Cargo.toml'


def package(binary, platform, output):
    if platform not in PLATFORMS or not binary.is_file() or binary.is_symlink():
        raise ValueError('A built sandbox access service and supported platform are required')
    metadata = json.loads(subprocess.check_output(['cargo', 'metadata', '--offline', '--locked', '--no-deps',
                                                   '--format-version', '1', '--manifest-path', MANIFEST]))
    version = next(p['version'] for p in metadata['packages'] if p['name'] == 'system-sandbox-access')
    output.mkdir(parents=True, exist_ok=True)
    archive = output / ('sandbox-access-' + platform + '.tar.gz')
    with archive.open('xb') as raw, gzip.GzipFile(fileobj=raw, mode='wb', filename='', mtime=0) as compressed, \
            tarfile.open(fileobj=compressed, mode='w') as bundle:
        for name, source, mode in [('bin/system-sandbox-access', binary, 0o755), ('LICENSE', Path('LICENSE'), 0o644)]:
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
    (output / 'component.json').write_text(json.dumps({
        'schema_version': 1, 'component': 'local-sandbox-access', 'version': version, 'platform': platform,
        'archive': archive.name, 'sha256': digest, 'bytes': archive.stat().st_size}, sort_keys=True) + '\n')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path,
                        default=Path(os.environ.get('CARGO_TARGET_DIR', 'packages/sandbox-access/target'))
                        / 'release/system-sandbox-access')
    parser.add_argument('--platform', required=True)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    package(args.binary, args.platform, args.output)
