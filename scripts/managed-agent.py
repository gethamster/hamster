#!/usr/bin/env python3
"""Package Agent from verified Git bundles and retain the completed result."""
import argparse
import fcntl
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys
import tempfile


def require(condition, message):
    if not condition:
        raise ValueError(message)


def git(root, *args):
    return subprocess.check_output(['git', '-C', str(root), *args], text=True).strip()


def prepare(inputs, identity, destination):
    require(re.fullmatch('[a-f0-9]{40}', identity.get('commit_sha', ''))
            and re.fullmatch('[a-f0-9]{40}', identity.get('tree_sha', '')), 'Exact source identity required')
    source = destination / 'source'
    sdk = destination / 'sdk.git'
    subprocess.run(['git', 'clone', '--quiet', str(inputs / 'source.bundle'), str(source)], check=True)
    require(git(source, 'rev-parse', 'HEAD') == identity['commit_sha']
            and git(source, 'rev-parse', 'HEAD^{tree}') == identity['tree_sha']
            and not git(source, 'status', '--porcelain'), 'System bundle identity differs')
    spec = importlib.util.spec_from_file_location('managed_native_package', source / 'apps/agent/scripts/native_package.py')
    package = importlib.util.module_from_spec(spec)
    before = sys.dont_write_bytecode
    try:
        sys.dont_write_bytecode = True
        spec.loader.exec_module(package)
    finally:
        sys.dont_write_bytecode = before
    revision = package.sdk_identity(source / 'apps/agent')['gitRevision']
    subprocess.run(['git', 'clone', '--quiet', '--mirror', str(inputs / 'sdk.bundle'), str(sdk)], check=True)
    require(git(sdk, 'rev-parse', 'HEAD') == revision, 'SDK bundle differs from the source-owned Cargo lock')
    return source, sdk


def digest(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def settings():
    names = ('EXECUTION_PROFILE', 'SANDBOX_BACKEND', 'MODEL_PROVIDER', 'MODEL_ID', 'CONTEXT_WINDOW_TOKENS')
    values = {name: os.environ[name] for name in names}
    require(values['EXECUTION_PROFILE'] in {'studio', 'local'}
            and values['SANDBOX_BACKEND'] in {'docker', 'process', 'ax', 'openshell'}
            and values['MODEL_PROVIDER'] in {'openai', 'chatgpt', 'anthropic', 'openrouter', 'tuara', 'vertex'}
            and re.fullmatch(r'[A-Za-z0-9_./-]{1,128}', values['MODEL_ID'])
            and 4096 <= int(values['CONTEXT_WINDOW_TOKENS']) <= 2000000, 'Invalid Agent execution settings')
    return values


def build(inputs, identity, output, cache):
    values = settings()
    compiler = subprocess.check_output(['rustc', '-vV'], text=True)
    sdk_heads = subprocess.check_output(['git', 'bundle', 'list-heads', str(inputs / 'sdk.bundle'), 'HEAD'], text=True).split()
    require(len(sdk_heads) == 2 and re.fullmatch('[a-f0-9]{40}', sdk_heads[0]), 'SDK bundle must contain its exact HEAD')
    key = {'source': identity, 'sdk_commit': sdk_heads[0], 'compiler': compiler,
           'platform': [platform.system(), platform.machine()], 'configuration': values}
    identifier = hashlib.sha256(json.dumps(key, sort_keys=True).encode()).hexdigest()
    # Each execution configuration keeps its own stage and Cargo target directory,
    # keyed only on its settings, never on the commit. Projects with different
    # settings then never wait on each other's build-directory lock, and the stable
    # stage path the binary records always matches the target that linked it.
    # The commit reaches the package only in manifest.json and the build receipt.
    configuration = hashlib.sha256(json.dumps(values, sort_keys=True).encode()).hexdigest()[:16]
    root = cache / 'managed-agent' / identifier
    root.mkdir(parents=True, exist_ok=True)
    with (root / 'build.lock').open('a') as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        completed = root / 'completed'
        if not completed.exists():
            with tempfile.TemporaryDirectory(prefix='build-', dir=root) as temporary:
                attempt = Path(temporary)
                source, sdk = prepare(inputs, identity, attempt)
                home = attempt / 'home'
                home.mkdir()
                subprocess.run(['git', 'config', '--file', str(home / '.gitconfig'),
                                'url.' + sdk.as_uri() + '.insteadOf', 'https://github.com/gethamster/adam.git'], check=True)
                env = {name: value for name, value in os.environ.items()
                       if name in {'PATH', 'CARGO_HOME', 'RUSTUP_HOME', 'TMPDIR', 'SDKROOT', 'MACOSX_DEPLOYMENT_TARGET', 'SCCACHE_DIR', 'SCCACHE_CACHE_SIZE', 'CARGO_BUILD_JOBS',
                                   'HTTP_PROXY', 'HTTPS_PROXY', 'ALL_PROXY', 'NO_PROXY',
                                   'http_proxy', 'https_proxy', 'all_proxy', 'no_proxy',
                                   'SSL_CERT_FILE', 'SSL_CERT_DIR', 'CARGO_HTTP_PROXY', 'CARGO_HTTP_CAINFO'}}
                env.update(HOME=str(home), CARGO_NET_GIT_FETCH_WITH_CLI='true', CARGO_INCREMENTAL='0')
                subprocess.run(['cargo', 'fetch', '--locked', '--manifest-path', 'apps/agent/Cargo.toml'], cwd=source, env=env, check=True)
                artifacts = attempt / 'artifacts'
                subprocess.run(['python3', 'apps/agent/scripts/native_package.py', 'build',
                                '--execution-profile', values['EXECUTION_PROFILE'], '--sandbox-backend', values['SANDBOX_BACKEND'],
                                '--model-provider', values['MODEL_PROVIDER'], '--model-id', values['MODEL_ID'],
                                '--context-window', values['CONTEXT_WINDOW_TOKENS'], '--output', str(artifacts),
                                '--target-dir', str(cache / ('agent-target-' + configuration)),
                                '--stage-dir', str(cache / ('agent-stage-' + configuration))], cwd=source, env=env, check=True)
                shutil.copyfile(source / 'LICENSE', artifacts / 'LICENSE')
                files = {path.name: digest(path) for path in artifacts.iterdir() if path.is_file()}
                require(any(name.endswith('.tar.gz') for name in files), 'Agent package is missing')
                (artifacts / 'build-receipt.json').write_text(json.dumps({'inputs': key, 'files': files}, sort_keys=True) + '\n')
                artifacts.rename(completed)
        receipt = json.loads((completed / 'build-receipt.json').read_text())
        require(receipt['inputs'] == key
                and {p.name for p in completed.iterdir()} == set(receipt['files']) | {'build-receipt.json'}
                and all(digest(completed / name) == value for name, value in receipt['files'].items()),
                'Retained Agent package differs from its build receipt')
        output.mkdir(parents=True, exist_ok=True)
        for path in completed.iterdir():
            require(path.is_file() and not path.is_symlink(), 'Unexpected retained Agent output')
            target = output / path.name
            if target.exists():
                require(digest(target) == digest(path), 'Refuse to replace a different Agent output')
            else:
                shutil.copyfile(path, target)
        print(json.dumps({'retained_build': identifier, 'artifacts': receipt['files']}, sort_keys=True))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--inputs', type=Path, default=os.environ.get('RELEASE_SOURCE_INPUTS'))
    parser.add_argument('--identity', default=os.environ.get('RELEASE_SOURCE_IDENTITY'))
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--cache', type=Path, default=os.environ.get('CARGO_TARGET_DIR'))
    args = parser.parse_args()
    require(args.inputs is not None and args.identity is not None and args.cache is not None, 'Verified source inputs and cache are required')
    build(args.inputs.resolve(), json.loads(args.identity), args.output.resolve(), args.cache.resolve())


if __name__ == '__main__':
    main()
