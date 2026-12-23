#!/usr/bin/env python3
"""Reuse the owning macOS Studio producer and retain its completed package."""
import contextlib
import fcntl
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tempfile

sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location('studio_native_producer', Path(__file__).with_name('native-local-darwin-build.py'))
producer = importlib.util.module_from_spec(spec)
spec.loader.exec_module(producer)


@contextlib.contextmanager
def studio_cache_turn(target):
    """Wait for this Mac's turn at the Studio build cache TARGET, shared by every commit.

    A Mac builder runs more than one release build at once, and the producer refuses a busy
    cache at once. Queue on a separate lock file first: the producer's own cache lock is
    taken through a new descriptor, and flock on one file from two descriptors of the same
    process conflicts, so waiting on that file would fail every build.
    """
    target.mkdir(mode=0o700, parents=True, exist_ok=True)
    lock_path = target / '.studio-producer.lock'
    producer.require(not lock_path.is_symlink(), 'Studio build cache lock must not be a symlink')
    with lock_path.open('a+') as lease:
        fcntl.flock(lease, fcntl.LOCK_EX)
        try:
            yield
        finally:
            fcntl.flock(lease, fcntl.LOCK_UN)


def controller_source(inputs):
    """The frozen commit and tree of the SRE source input.

    A registered Mac receives only the bundles, each checked against its signed job, so there
    the identity comes from the bundle. It must be the installation's pinned commit. Writing it
    beside the bundle gives the producer the same two files on every kind of worker.
    """
    record = inputs / 'sre.json'
    if not record.exists():
        with tempfile.TemporaryDirectory() as temporary:
            git = ['git', '-C', temporary]
            subprocess.run([*git, 'init', '--quiet', '--bare'], check=True)
            subprocess.run([*git, 'fetch', '--quiet', str(inputs / 'sre.bundle'), 'HEAD'], check=True)
            commit, tree = subprocess.check_output([*git, 'rev-parse', 'FETCH_HEAD', 'FETCH_HEAD^{tree}'], text=True).split()
        pins = json.loads((Path(__file__).resolve().parents[1] / 'distribution/dependency-preparation/sources.json').read_text())
        producer.require(commit == pins['sre']['commit'], 'Controller revision differs from the installation source manifest')
        record.write_text(json.dumps({'commit_sha': commit, 'tree_sha': tree}))
    return json.loads(record.read_bytes())


def main():
    producer.require(platform.system() == 'Darwin' and platform.machine() == 'arm64', 'Use the native macOS ARM64 worker')
    identity = json.loads(os.environ['RELEASE_SOURCE_IDENTITY'])
    inputs = Path(os.environ['RELEASE_SOURCE_INPUTS']).resolve()
    artifacts = Path(os.environ['RELEASE_ARTIFACT_INPUTS']).resolve()
    preparation_receipt = json.loads((artifacts / 'preparation-worker/receipt.json').read_bytes())
    controller_identity = controller_source(inputs)
    cache = Path(os.environ['CARGO_TARGET_DIR']).resolve()
    tools = {name: subprocess.check_output(command, text=True).strip() for name, command in {
        'rustc': ['rustc', '-vV'], 'node': ['node', '--version'], 'npm': ['npm', '--version']}.items()}
    key = {'source': identity, 'tools': tools, 'platform': 'darwin/arm64',
           'preparation_worker': preparation_receipt, 'preparation_controller': controller_identity}
    identifier = hashlib.sha256(json.dumps(key, sort_keys=True).encode()).hexdigest()
    root = cache / 'managed-studio' / identifier
    root.mkdir(parents=True, exist_ok=True)
    with (root / 'build.lock').open('a') as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        completed = root / 'completed'
        if not completed.exists():
            with tempfile.TemporaryDirectory(prefix='attempt-', dir=root) as temporary:
                attempt = Path(temporary).resolve()
                source = attempt / 'source'
                subprocess.run(['git', 'clone', '--quiet', str(inputs / 'source.bundle'), str(source)], check=True)
                subprocess.run(['git', '-C', str(source), 'checkout', '--quiet', '--detach', identity['commit_sha']], check=True)
                producer.require(producer.source_identity(source, identity['commit_sha']) == identity['tree_sha'], 'Source bundle identity differs')
                version = identity['commit_sha']
                def execute(command, cwd, env, log):
                    try:
                        producer.execute(command, cwd, env, log)
                    finally:
                        if log.exists():
                            with log.open() as stream:
                                shutil.copyfileobj(stream, sys.stdout)
                            sys.stdout.flush()
                with studio_cache_turn(cache / 'studio-target'):
                    producer.build('studio', source, identity['commit_sha'], version, attempt / 'work',
                                   cache / 'studio-target', attempt / 'package', jobs=2, runner=execute,
                                   preparation_inputs=artifacts, preparation_sources=inputs)
                package = attempt / 'package'
                # The controller retains the downloadable archive, not another copy of its expanded payload.
                files = ['studio-darwin-arm64.tar.gz']
                retained = attempt / 'retained'
                retained.mkdir()
                for name in files:
                    shutil.copyfile(package / name, retained / name)
                receipt = {'inputs': key, 'files': {name: producer.assembly.sha(retained / name) for name in files}}
                (retained / 'build-receipt.json').write_text(json.dumps(receipt, sort_keys=True) + '\n')
                retained.rename(completed)
        receipt = json.loads((completed / 'build-receipt.json').read_text())
        producer.require(receipt['inputs'] == key and all(producer.assembly.sha(completed / name) == value for name, value in receipt['files'].items()), 'Retained Studio package changed')
        output = Path('dist-native-studio')
        output.mkdir(exist_ok=True)
        for path in completed.iterdir():
            target = output / path.name
            producer.require(not target.exists() or producer.assembly.sha(target) == producer.assembly.sha(path), 'Studio output conflicts')
            shutil.copyfile(path, target)
        print(json.dumps({'retained_build': identifier, 'artifacts': receipt['files']}, sort_keys=True))


if __name__ == '__main__':
    main()
