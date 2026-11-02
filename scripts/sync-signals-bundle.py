#!/usr/bin/env python3
"""Import a committed Signals bundle, or verify the generated copy offline."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess

ROOT = Path(__file__).resolve().parent.parent
DEST = ROOT / 'signals'
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--source', type=Path, help='clean committed oss-signals checkout')
args = parser.parse_args()
lock_path = DEST / 'bundle.lock.json'
if args.source:
    source = args.source.resolve()
    subprocess.run(['git', '-C', str(source), 'diff', '--exit-code', 'HEAD', '--', 'bundle'], check=True)
    untracked = subprocess.check_output(['git', '-C', str(source), 'ls-files', '--others', '--exclude-standard', 'bundle']).strip()
    if untracked:
        raise SystemExit('Commit the bundle before importing it')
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
            'revision': subprocess.check_output(['git', '-C', str(source), 'rev-parse', 'HEAD'], text=True).strip()}
    lock_path.write_text(json.dumps(lock, indent=2) + '\n')
lock = json.loads(lock_path.read_text())
for name, digest in lock['files'].items():
    if hashlib.sha256((DEST / name).read_bytes()).hexdigest() != digest:
        raise SystemExit(f'Generated resource changed: {name}; edit oss-signals and sync again')
print(f"Verified Signals {lock['revision']} ({len(lock['files'])} resources)")
