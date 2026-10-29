#!/usr/bin/env python3
"""Run the ADR 0005 delivery contract in a disposable local PostgreSQL schema."""
import argparse
import json
import os
from pathlib import Path
import subprocess

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--foundation-runtime', required=True, type=Path)
parser.add_argument('--log', required=True, type=Path)
parser.add_argument('--contract', default='ordered_delivery_and_authorized_recovery',
                    choices=['ordered_delivery_and_authorized_recovery',
                             'generation_bindings_suspension_and_wake'])
args = parser.parse_args()
server = Path(__file__).resolve().parents[1]
log = args.log.resolve()
if log.is_relative_to(server.parents[2]):
    parser.error('Keep runtime logs outside the System checkout.')
environment = dict(os.environ)
environment['TEST_DATABASE_URL'] = json.loads(
    (args.foundation_runtime / 'knowledge-env.json').read_text()
)['TEST_DATABASE_URL']
fd = os.open(log, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
with os.fdopen(fd, 'w') as output:
    result = subprocess.run([
        'cargo', 'test', '--manifest-path', str(server / 'Cargo.toml'), '--lib',
        args.contract, '--', '--ignored', '--nocapture',
    ], env=environment, stdout=output, stderr=subprocess.STDOUT)
print(f'{args.contract} exit: {result.returncode}. Private log: {log}')
raise SystemExit(result.returncode)
