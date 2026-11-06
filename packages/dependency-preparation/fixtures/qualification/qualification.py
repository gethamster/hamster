#!/usr/bin/env python3
"""Run inside a normal Delivery checkout; never creates or publishes preparation."""
import argparse
import json
import os
from pathlib import Path
import platform
import re
import stat
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parent
CACHE_ROOTS = {
    'python': [Path('/sandbox/.cache/uv')],
    'node': [Path('/sandbox/.npm/_cacache')],
    'rust': [Path('/sandbox/.cargo/registry'), Path('/sandbox/.cache/sccache')],
    'go': [Path('/sandbox/go/pkg/mod'), Path('/sandbox/.cache/go-build')],
}


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def run(command, workspace):
    result = subprocess.run(command, cwd=ROOT / workspace, text=True,
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=600)
    sys.stderr.write(result.stdout)
    result.check_returncode()
    return result.stdout


def disk_bytes(paths):
    seen, total = set(), 0
    for root in paths:
        if not root.exists():
            continue
        for current, directories, files in os.walk(root, followlinks=False):
            directories[:] = [name for name in directories if not (Path(current) / name).is_symlink()]
            for name in files:
                metadata = (Path(current) / name).lstat()
                identity = (metadata.st_dev, metadata.st_ino)
                if stat.S_ISREG(metadata.st_mode) and identity not in seen:
                    seen.add(identity)
                    total += metadata.st_blocks * 512
    return total


def restored_receipts(phase):
    status_file = Path('/sandbox/.system-minion/dependency-preparation.json')
    status = json.loads(status_file.read_text()) if status_file.is_file() else {'status': 'installing_normally'}
    if phase == 'cold':
        require(status.get('status') != 'reused', 'Cold thread unexpectedly restored dependencies')
        return []
    require(status.get('status') == 'reused', 'Warm thread did not report preparation reuse')
    reused = {entry['build_id'] for entry in status.get('preparations', []) if entry.get('status') == 'reused'}
    index = json.loads(Path('/sandbox/.system-minion/current/dependencies/index.json').read_text())
    receipts = [entry for entry in index if entry['build_id'] in reused]
    ecosystems = {entry['preparation']['ecosystem'] for entry in receipts}
    require(ecosystems >= set(CACHE_ROOTS), 'Warm thread did not restore all four ecosystem preparations')
    return [{'build_id': entry['build_id'], 'ecosystem': entry['preparation']['ecosystem'],
             'fingerprint': entry['preparation']['fingerprint'],
             'artifact_bytes': sum(item['size'] for item in entry['artifacts'])} for entry in receipts]


def qualify(phase, target):
    architecture = {'aarch64': 'arm64', 'arm64': 'arm64', 'x86_64': 'amd64'}.get(platform.machine())
    require(platform.system() == 'Linux' and target == 'linux/' + str(architecture), 'Actual platform differs from fixture target')
    receipts = restored_receipts(phase)
    results = {}
    for ecosystem in ('python', 'node', 'rust', 'go'):
        started = time.monotonic()
        if ecosystem == 'python':
            output = run(['uv', 'sync', '--frozen', '--all-groups'] + (['--offline'] if phase == 'warm' else []), ecosystem)
            native = run(['.venv/bin/python', 'test_proof.py'], ecosystem)
            require('_speedups' in native and '.so' in native, 'Python native extension was not exercised')
            builds = len(re.findall(r'^\s*Building simplejson', output, re.M))
            require(builds > 0 if phase == 'cold' else builds == 0, 'Python wheel build/reuse evidence differs from phase')
            proof = {'source_builds': builds, 'native_extension_passed': True, 'offline': phase == 'warm'}
        elif ecosystem == 'node':
            require(run(['node', '--version'], ecosystem).strip() == 'v26.13.0', 'Unexpected Node fixture toolchain')
            run(['npm', 'ci', '--no-audit', '--no-fund'] + (['--offline'] if phase == 'warm' else []), ecosystem)
            run(['npm', 'run', 'test'], ecosystem)
            proof = {'offline_store_install': phase == 'warm', 'checkout_install_script_passed': True}
        elif ecosystem == 'rust':
            require(os.environ.get('SCCACHE_SERVER_UDS') == '/sandbox/.sccache.sock', 'Compiler cache Unix socket is not configured')
            run(['sccache', '--zero-stats'], ecosystem)
            run(['cargo', 'test', '--workspace', '--all-targets', '--locked'], ecosystem)
            require(Path('/sandbox/.sccache.sock').is_socket(), 'Compiler cache did not use its Unix socket')
            output = run(['sccache', '--stop-server'], ecosystem)
            hits = int(re.search(r'^Cache hits\s+(\d+)\s*$', output, re.M)[1])
            misses = int(re.search(r'^Cache misses\s+(\d+)\s*$', output, re.M)[1])
            require(hits == 0 and misses > 0 if phase == 'cold' else hits > 0, 'Rust compiler cache evidence differs from phase')
            proof = {'cache_hits': hits, 'cache_misses': misses, 'unix_socket': True}
        else:
            output = run(['go', 'test', '-x', './...'], ecosystem)
            compilers = len(re.findall(r'/pkg/tool/linux_(?:amd64|arm64)/compile ', output))
            require(compilers > 0 if phase == 'cold' else compilers == 0, 'Go compilation reuse differs from phase')
            proof = {'compiler_invocations': compilers}
        results[ecosystem] = {'tests_passed': True, 'elapsed_ms': round((time.monotonic() - started) * 1000, 3),
                              'disk_bytes': disk_bytes([ROOT / ecosystem, *CACHE_ROOTS[ecosystem]]), **proof}
    binding = json.loads(Path('/sandbox/.system-minion/current/binding.json').read_text())
    return {'schema_version': 1, 'phase': phase, 'platform': target, 'ecosystems': results,
            'sandbox_id': binding['sandboxId'], 'generation': binding['generation'],
            'thread_id': binding['threadId'], 'preparation_receipts': receipts}


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--phase', required=True, choices=('cold', 'warm'))
    parser.add_argument('--platform', required=True, choices=('linux/arm64', 'linux/amd64'))
    options = parser.parse_args()
    # validation_run preserves stdout followed by stderr, then bounds the tail.
    # Emit the compact proof last on stderr so verbose compiler output cannot hide it.
    print('DEPENDENCY_PREPARATION_PROOF=' + json.dumps(qualify(options.phase, options.platform), separators=(',', ':')), file=sys.stderr)
