#!/usr/bin/env python3
"""Import a committed Signals bundle, or verify the generated copy offline."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import re
import tempfile

ROOT = Path(__file__).resolve().parent.parent
DEST = ROOT / 'signals'
parser = argparse.ArgumentParser(description=__doc__)
inputs=parser.add_mutually_exclusive_group()
inputs.add_argument('--source', type=Path, help='clean committed oss-signals candidate checkout')
inputs.add_argument('--image', help='locally available immutable Signals release image reference')
args = parser.parse_args()
lock_path = DEST / 'bundle.lock.json'
temporary=None
metadata={}
if args.image:
    if not re.fullmatch(r'(?:[^\s]+@)?sha256:[a-f0-9]{64}',args.image):
        raise SystemExit('Use an immutable Signals image digest')
    labels=json.loads(subprocess.check_output(['docker','image','inspect',args.image,'--format','{{json .Config.Labels}}'],text=True))
    revision=labels.get('org.opencontainers.image.revision','')
    if not re.fullmatch(r'[a-f0-9]{40}',revision):
        raise SystemExit('Release image must identify its source revision')
    temporary=tempfile.TemporaryDirectory(prefix='signals-bundle-')
    container=subprocess.check_output(['docker','create',args.image],text=True).strip()
    try:
        subprocess.run(['docker','cp',container+':/opt/signals/bundle',temporary.name],check=True,stdout=subprocess.DEVNULL)
        subprocess.run(['docker','cp',container+':/opt/signals/release.json',temporary.name],check=True,stdout=subprocess.DEVNULL)
    finally:
        subprocess.run(['docker','rm',container],check=True,stdout=subprocess.DEVNULL)
    args.source=Path(temporary.name)
    # Record the image by digest only; its registry is the publisher's.
    metadata={'image_digest':'sha256:'+args.image.rsplit('sha256:',1)[1],'revision':revision,'version':json.loads((args.source/'release.json').read_text())['version']}
if args.source:
    source = args.source.resolve()
    if not args.image:
        subprocess.run(['git', '-C', str(source), 'diff', '--exit-code', 'HEAD', '--', 'bundle'], check=True)
        untracked = subprocess.check_output(['git', '-C', str(source), 'ls-files', '--others', '--exclude-standard', 'bundle']).strip()
        if untracked:
            raise SystemExit('Commit the bundle before importing it')
        metadata={'revision':subprocess.check_output(['git','-C',str(source),'rev-parse','HEAD'],text=True).strip(),'version':json.loads((source/'release.json').read_text())['version']}
    manifest = json.loads((source / 'bundle/manifest.json').read_text())
    if manifest['schema_version'] != 1:
        raise SystemExit('Unsupported Signals bundle version')
    for name, digest in manifest['files'].items():
        path = Path(name)
        if path.is_absolute() or '..' in path.parts or len(path.parts) < 2:
            raise SystemExit('Invalid Signals bundle path')
        raw = (source / 'bundle' / path).read_bytes()
        if hashlib.sha256(raw).hexdigest() != digest:
            raise SystemExit(f'Bundle digest mismatch: {name}')
    for name in manifest['files']:
        path = DEST / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes((source / 'bundle' / name).read_bytes())
        path.chmod((source / 'bundle' / name).stat().st_mode & 0o777)
    lock = {**manifest, 'repository': 'https://github.com/gethamster/oss-signals',
            **metadata}
    lock_path.write_text(json.dumps(lock, indent=2) + '\n')
lock = json.loads(lock_path.read_text())
for name, digest in lock['files'].items():
    if hashlib.sha256((DEST / name).read_bytes()).hexdigest() != digest:
        raise SystemExit(f'Generated resource changed: {name}; edit oss-signals and sync again')
print(f"Verified Signals {lock['revision']} ({len(lock['files'])} resources)")

if temporary:
    temporary.cleanup()
