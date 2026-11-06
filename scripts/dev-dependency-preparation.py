#!/usr/bin/env python3
"""Acquire the installation-pinned local preparation tools, never customer recipes."""
import argparse
import fcntl
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile


def sha(path):
    value = hashlib.sha256()
    with path.open('rb') as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b''): value.update(block)
    return value.hexdigest()


def run(arguments, **kwargs):
    subprocess.run([str(value) for value in arguments], check=True, **kwargs)


def checkout(root, name, pin):
    output = root / (name + '-' + pin['commit'])
    if not output.exists():
        override = os.environ.get('SUPABUILD_PREPARATION_' + name.upper() + '_SOURCE')
        # An explicit local source can supply an unpublished accepted revision;
        # the resulting clone is still checked out and verified at the exact pin.
        run(['git', 'clone', '--quiet', '--no-checkout', override or pin['remote'], output])
        run(['git', '-C', output, 'checkout', '--quiet', '--detach', pin['commit']])
    actual = subprocess.check_output(['git', '-C', str(output), 'rev-parse', 'HEAD'], text=True).strip()
    dirty = subprocess.check_output(['git', '-C', str(output), 'status', '--porcelain'], text=True).strip()
    if actual != pin['commit'] or dirty: raise ValueError('Preparation source differs from its installation pin')
    return output


def installed(pin, platform):
    state = Path(os.environ.get('SYSTEM_NATIVE_STATE_DIR', str(Path.home() / '.local/share/hamster-system')))
    config = state / 'config/dependency-preparation'
    try:
        service = json.loads((config / 'service.json').read_text())
        controller = json.loads((config / 'controller.json').read_text())
        root = Path(service['controller']).parent.parent
        binding = json.loads((root / 'installation.json').read_text())
        runtime = controller['runtime']
        if runtime['platform'] != platform: return None
        for name in ['releases', 'sre']:
            if binding['source_inputs'][name]['commit_sha'] != pin[name]['commit']: return None
        for file, key in [('worker_binary', 'worker_sha256'), ('preparation_module', 'preparation_sha256')]:
            if sha(Path(runtime[file])) != binding['runtime'][key]: return None
        return {'releases_binary': service['releases'], 'controller': service['controller'], 'runtime': runtime}
    except (OSError, KeyError, ValueError):
        return None


def prepare(system, root, platform):
    root.mkdir(parents=True, exist_ok=True, mode=0o700)
    pins = json.loads((system / 'distribution/dependency-preparation/sources.json').read_text())
    with (root / 'tools.lock').open('w') as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        result = installed(pins, platform)
        identity = hashlib.sha256(json.dumps([pins, platform], sort_keys=True).encode()).hexdigest()
        tools = root / identity
        tools.mkdir(exist_ok=True)
        cached = tools / 'tools.json'
        if result is None and cached.is_file():
            candidate = json.loads(cached.read_text())
            if all(sha(Path(candidate[key])) == candidate['digests'][key] for key in ['releases_binary', 'controller']):
                if sha(Path(candidate['runtime']['worker_binary'])) == candidate['runtime']['worker_sha256']:
                    result = candidate
        if result is None:
            releases = checkout(root, 'releases', pins['releases'])
            sre = checkout(root, 'sre', pins['sre'])
            # Build host control plane and Linux worker outside all Delivery environments.
            target = tools / 'host-target'
            environment = os.environ.copy()
            environment.update(CARGO_INCREMENTAL='0', CARGO_PROFILE_RELEASE_DEBUG='0', CARGO_BUILD_JOBS='2')
            run(['cargo', 'build', '--locked', '--release', '--bin', 'releases', '--manifest-path', releases / 'Cargo.toml',
                 '--target-dir', target], env=environment)
            host = tools / 'releases-host'
            shutil.copy2(target / 'release/releases', host)
            shutil.rmtree(target)
            linux_target = tools / 'linux-target'
            linux_target.mkdir(exist_ok=True)
            # No Docker socket, credentials, or other project directories enter this builder.
            # The rust image and source revision are installation pins.
            run(['docker', 'run', '--rm', '--platform', platform,
                 '--mount', 'type=bind,source=' + str(releases) + ',target=/source,readonly',
                 '--mount', 'type=bind,source=' + str(linux_target) + ',target=/target',
                 '--env', 'CARGO_TARGET_DIR=/target', '--env', 'CARGO_INCREMENTAL=0',
                 '--env', 'CARGO_PROFILE_RELEASE_DEBUG=0', '--env', 'CARGO_BUILD_JOBS=2',
                 pins['rust_image'], 'cargo', 'build', '--locked', '--release', '--bin', 'releases',
                 '--manifest-path', '/source/Cargo.toml'])
            worker = tools / 'releases-linux'
            shutil.copy2(linux_target / 'release/releases', worker)
            shutil.rmtree(linux_target)
            controller = tools / 'controller'
            controller.mkdir(exist_ok=True)
            for file in (sre / 'managed-releases').glob('*.py'):
                if not file.name.startswith('test_'): shutil.copy2(file, controller / file.name)
            result = {'releases_binary': str(host), 'controller': str(controller / 'local_service.py'),
                      'runtime': {'platform': platform, 'engine_image': pins['engine_image'],
                                  'worker_binary': str(worker), 'worker_sha256': sha(worker)},
                      'digests': {'releases_binary': sha(host), 'controller': sha(controller / 'local_service.py')}}
            cached.write_text(json.dumps(result, sort_keys=True) + '\n')
        spec = importlib.util.spec_from_file_location('preparation_package', system / 'scripts/dependency-preparation-package.py')
        package = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(package)
        source = system / 'packages/dependency-preparation'
        files = [p.relative_to(source).as_posix() for p in source.rglob('*')
                 if p.is_file() and '__pycache__' not in p.parts and 'tests' not in p.parts]
        with tempfile.TemporaryDirectory(dir=tools) as temp:
            archive = Path(temp) / 'module.tar'
            package.archive(source, archive, files)
            digest = sha(archive)
            module = tools / ('module-' + digest + '.tar')
            if not module.exists(): shutil.copyfile(archive, module)
        result['runtime'].update(preparation_module=str(module), preparation_sha256=digest)
        output = root / 'local.json'
        temporary = output.with_suffix('.partial')
        temporary.write_text(json.dumps(result, sort_keys=True) + '\n')
        temporary.replace(output)
        return output


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--system', type=Path, required=True)
    parser.add_argument('--state', type=Path, required=True)
    parser.add_argument('--platform', choices=['linux/arm64', 'linux/amd64'], required=True)
    args = parser.parse_args()
    prepare(args.system.resolve(), args.state.resolve(), args.platform)
