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
        with tempfile.TemporaryDirectory(prefix=name + '-source-', dir=root) as temporary:
            staged = Path(temporary) / 'source'
            run(['git', 'clone', '--quiet', '--no-checkout', override or pin['remote'], staged], env={**os.environ, 'GIT_TERMINAL_PROMPT': '0'})
            run(['git', '-C', staged, 'checkout', '--quiet', '--detach', pin['commit']])
            staged.rename(output)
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


def retained_binaries(root, pins, platform):
    # Controller/interpreter upgrades do not recompile an unchanged Releases worker.
    for record in sorted(root.glob('*/tools.json')):
        try:
            previous = json.loads(record.with_name('sources.json').read_text())
            expected = hashlib.sha256(json.dumps([previous, platform], sort_keys=True).encode()).hexdigest()
            if record.parent.name != expected or any(previous[key] != pins[key] for key in ['releases', 'rust_image', 'ubuntu_image']):
                continue
            candidate = json.loads(record.read_text())
            host = Path(candidate['releases_binary'])
            worker = Path(candidate['runtime']['worker_binary'])
            if candidate['runtime']['platform'] != platform: continue
            if sha(host) == candidate['files'][str(host)] and sha(worker) == candidate['runtime']['worker_sha256']:
                return host, worker
        except (OSError, KeyError, ValueError):
            continue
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
        (tools / 'sources.json').write_text(json.dumps(pins, sort_keys=True) + '\n')
        cached = tools / 'tools.json'
        if result is None and cached.is_file():
            candidate = json.loads(cached.read_text())
            files = candidate.get('files', {})
            if files and all(sha(Path(path)) == digest for path, digest in files.items()):
                if sha(Path(candidate['runtime']['worker_binary'])) == candidate['runtime']['worker_sha256']:
                    result = candidate
        if result is None:
            sre = checkout(root, 'sre', pins['sre'])
            retained = retained_binaries(root, pins, platform)
            if retained is not None:
                host, worker = tools / 'releases-host', tools / 'releases-linux'
                if retained[0] != host: shutil.copy2(retained[0], host)
                if retained[1] != worker: shutil.copy2(retained[1], worker)
            else:
                releases = checkout(root, 'releases', pins['releases'])
                # Build host control plane and Linux worker outside all Delivery environments.
                target = tools / 'host-target'
                environment = {key: value for key, value in os.environ.items()
                               if not (key.startswith('CARGO_') and key != 'CARGO_HOME')
                               and key not in ('ANTHROPIC_API_KEY', 'CLAUDE_CODE_OAUTH_TOKEN')}
                environment.update(CARGO_INCREMENTAL='0', CARGO_PROFILE_RELEASE_DEBUG='0', CARGO_BUILD_JOBS='2')
                run(['cargo', 'build', '--locked', '--release', '--bin', 'releases', '--manifest-path', releases / 'Cargo.toml',
                     '--target-dir', target], env=environment)
                host = tools / 'releases-host'
                shutil.copy2(target / 'release/releases', host)
                shutil.rmtree(target)
                linux_target = tools / 'linux-target'
                linux_target.mkdir(exist_ok=True)
                if shutil.disk_usage(root).free < 8 * 1024**3:
                    raise OSError('At least 8 GiB of free disk is required to provision the Linux preparation tools')
                builder_image = 'system-preparation-tools:' + hashlib.sha256((identity + str(root)).encode()).hexdigest()[:24]
                with tempfile.TemporaryDirectory(dir=tools) as context:
                    context = Path(context)
                    (context / 'Dockerfile').write_text(
                        'FROM ' + pins['rust_image'] + ' AS toolchain\n'
                        'FROM ' + pins['ubuntu_image'] + '\n'
                        'RUN apt-get update && apt-get install -y --no-install-recommends build-essential clang ca-certificates git pkg-config libssl-dev && rm -rf /var/lib/apt/lists/*\n'
                        'COPY --from=toolchain /usr/local/rustup /usr/local/rustup\n'
                        'COPY --from=toolchain /usr/local/cargo /usr/local/cargo\n'
                        'ENV PATH=/usr/local/cargo/bin:$PATH RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo RUSTUP_TOOLCHAIN=1.98.0\n')
                    run(['docker', 'build', '--platform', platform, '--label', 'system.preparation-tools=' + identity,
                         '--tag', builder_image, context])
                # No Docker socket, credentials, or other project directories enter this builder.
                # The rust image and source revision are installation pins.
                try:
                    run(['docker', 'run', '--rm', '--platform', platform,
                         '--mount', 'type=bind,source=' + str(releases) + ',target=/source,readonly',
                         '--mount', 'type=bind,source=' + str(linux_target) + ',target=/target',
                         '--env', 'CARGO_TARGET_DIR=/target', '--env', 'CARGO_INCREMENTAL=0',
                         '--env', 'CARGO_PROFILE_RELEASE_DEBUG=0', '--env', 'CARGO_BUILD_JOBS=2',
                         builder_image, 'cargo', 'build', '--locked', '--release', '--bin', 'releases',
                         '--manifest-path', '/source/Cargo.toml'])
                    worker = tools / 'releases-linux'
                    shutil.copy2(linux_target / 'release/releases', worker)
                    shutil.rmtree(linux_target)
                finally:
                    subprocess.run(['docker', 'image', 'rm', builder_image], check=False, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            controller = tools / 'controller'
            controller.mkdir(exist_ok=True)
            for file in (sre / 'managed-releases').glob('*.py'):
                if not file.name.startswith('test_'): shutil.copy2(file, controller / file.name)
            result = {'releases_binary': str(host), 'controller': str(controller / 'local_service.py'),
                      'runtime': {'platform': platform, 'engine_image': pins['engine_image'],
                                  'worker_binary': str(worker), 'worker_sha256': sha(worker)},
                      'files': {str(path): sha(path) for path in [host, worker, *controller.glob('*.py')]}}
            cached.write_text(json.dumps(result, sort_keys=True) + '\n')
        spec = importlib.util.spec_from_file_location('preparation_package', system / 'scripts/dependency-preparation-package.py')
        package = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(package)
        source = system / 'packages/dependency-preparation'
        files = package.implementation_files(source)
        with tempfile.TemporaryDirectory(dir=tools) as temp:
            archive = Path(temp) / 'module.tar'
            package.archive(source, archive, files)
            digest = sha(archive)
            module = tools / ('module-' + digest + '.tar')
            if not module.exists(): shutil.copyfile(archive, module)
        python_spec = importlib.util.spec_from_file_location('preparation_python', system / 'scripts/preparation-python.py')
        python_runtime = importlib.util.module_from_spec(python_spec)
        python_spec.loader.exec_module(python_runtime)
        interpreter = python_runtime.discover()
        if interpreter is None:
            import platform as host_platform
            host = ('darwin' if host_platform.system() == 'Darwin' else 'linux') + '/' + ('arm64' if host_platform.machine() in ('arm64', 'aarch64') else 'amd64')
            pin = pins['python'][host]
            archive = tools / ('python-' + pin['sha256'] + '.tar.gz')
            if not archive.exists(): python_runtime.download(pin, archive)
            interpreter = python_runtime.unpack(archive, pin, tools)
        result['python'] = str(interpreter)
        result['runtime'].update(preparation_module=str(module), preparation_sha256=digest)
        output = root / 'local.json'
        temporary = output.with_suffix('.partial')
        temporary.write_text(json.dumps(result, sort_keys=True) + '\n')
        temporary.replace(output)
        # This slot stops its previous services before provisioning. Retire only
        # our content-addressed tool directories, never installed System resources.
        import re
        for previous in root.iterdir():
            obsolete_tool = previous != tools and re.fullmatch('[a-f0-9]{64}', previous.name)
            obsolete_source = any(re.fullmatch(name + '-[a-f0-9]{40}', previous.name) and previous.name != name + '-' + pins[name]['commit'] for name in ['releases', 'sre'])
            if previous.is_dir() and not previous.is_symlink() and (obsolete_tool or obsolete_source):
                shutil.rmtree(previous)
        return output


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--system', type=Path, required=True)
    parser.add_argument('--state', type=Path, required=True)
    parser.add_argument('--platform', choices=['linux/arm64', 'linux/amd64'], required=True)
    args = parser.parse_args()
    prepare(args.system.resolve(), args.state.resolve(), args.platform)
