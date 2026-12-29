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


# These run from the whole repository before the listed files are written, so a missing one would not stop the build by itself.
BUILT_BY = ('.dagger/pyproject.toml', '.dagger/src/system_build', 'dagger.json', 'scripts/cache-guard.sh', 'scripts/managed-agent.py')


def listed(source, recipe):
    """The paths RECIPE lists in `source_paths` at the source's own commit.

    Releases queues a build only when one of them changes, and a release takes two commits
    with the same content of them for the same agent. A file the build reads and the recipe
    does not list would therefore ship stale or untested, so a build sees no other file."""
    paths = json.loads(git(source, 'show', 'HEAD:' + recipe)).get('source_paths')
    require(isinstance(paths, list) and paths and all(isinstance(path, str) and re.fullmatch(r'[A-Za-z0-9_.@/-]+', path)
                                                    and not path.startswith('/') and '..' not in path.split('/') for path in paths),
            f'{recipe} must list the files of the build in source_paths')
    held = set(git(source, 'ls-tree', '-r', '-t', '--name-only', 'HEAD').splitlines())
    absent = [path for path in paths if path.rstrip('/') not in held]
    require(not absent, f'{recipe} lists what the source does not have: {", ".join(absent)}')
    unnamed = [path for path in (recipe, *BUILT_BY) if not any(path == name.rstrip('/') or path.startswith(name.rstrip('/') + '/') for name in paths)]
    require(not unnamed, f'{recipe} must also list what builds the agent in source_paths: {", ".join(unnamed)}')
    return paths


def recipe(system, target=None):
    """The recipe whose list a build of this script follows; None on a Mac, which builds from the whole source."""
    if system != 'Linux':
        return None
    return '.dagger/sandbox-agent-darwin.json' if target else '.dagger/agent.json'  # Their lists are the same.


def unlisted(recipe):
    return (f'This build sees only the files that {recipe} lists in source_paths. If the error above names a file of '
            'this repository that is missing, add its path to that list.')


def prepare(inputs, identity, destination, recipe=None):
    require(re.fullmatch('[a-f0-9]{40}', identity.get('commit_sha', ''))
            and re.fullmatch('[a-f0-9]{40}', identity.get('tree_sha', '')), 'Exact source identity required')
    source = destination / 'source'
    sdk = destination / 'sdk.git'
    subprocess.run(['git', 'clone', '--quiet', '--no-checkout', str(inputs / 'source.bundle'), str(source)], check=True)
    if recipe:
        # The commit stays whole and Git still calls the tree clean; the other files are never written.
        subprocess.run(['git', '-C', str(source), 'sparse-checkout', 'set', '--no-cone', '--stdin'], check=True, text=True,
                       input=''.join('/' + path + '\n' for path in listed(source, recipe)))
    subprocess.run(['git', '-C', str(source), 'checkout', '--quiet'], check=True)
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
    if recipe:
        try:  # The packager's own command hides what it misses, so ask here, before anything compiles.
            package.source_files(source / 'apps/agent')
        except (OSError, ValueError) as error:
            raise ValueError(f'{error}\n{unlisted(recipe)}') from error
    revision = package.sdk_identity(source / 'apps/agent')['gitRevision']
    subprocess.run(['git', 'clone', '--quiet', '--mirror', str(inputs / 'sdk.bundle'), str(sdk)], check=True)
    supplied = git(sdk, 'rev-parse', 'HEAD')
    # Releases reads this commit from the lock (.dagger/agent.json, source_inputs), so the
    # two differ only when the Releases that queued the build does not read that declaration.
    require(supplied == revision,
            f'The sdk source input is adam commit {supplied}, and apps/agent/Cargo.lock pins {revision}. '
            'Update the Releases service that queued this build: it must take the commit from the recipe.')
    return source, sdk


def digest(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def verdict(artifacts, target=None):
    """The verified oss-verdict build the controller supplied, or None when it supplied none.

    `oss-verdict` is an ordinary Releases application build of that project. The worker
    has already checked its receipt and bytes against the frozen configuration; this
    repeats the checks that decide what the sandbox agent delivers: a succeeded build
    for this platform with its required checks passed, and the selected executable and
    license matching the receipt.
    """
    root = None if artifacts is None else artifacts / 'oss-verdict'
    if root is None or not (root / 'receipt.json').exists():
        return None
    receipt_bytes = (root / 'receipt.json').read_bytes()
    receipt = json.loads(receipt_bytes)
    build, outcome = receipt['build'], receipt['result']['outcome']
    target = 'linux/arm64' if target else {'x86_64': 'linux/amd64', 'aarch64': 'linux/arm64', 'arm64': 'linux/arm64'}.get(platform.machine())
    require(platform.system() == 'Linux' and build['state'] == 'succeeded' and outcome['status'] == 'succeeded'
            and build['configuration']['platform'] == target
            and re.fullmatch('[a-f0-9]{40}', build['source']['commit_sha']),
            'oss-verdict input is not a succeeded build for this platform')
    checks = outcome['checks']
    require({row['name'] for row in checks} == set(build['configuration']['required_checks'])
            and all(row['passed'] is True for row in checks), 'oss-verdict input lacks its required check evidence')
    rows = {row['name']: row for row in outcome['artifacts']}
    files = {}
    for name in ('oss-verdict', 'LICENSE'):
        path = root / 'artifacts' / name
        require(name in rows and path.is_file() and not path.is_symlink()
                and path.stat().st_size == rows[name]['size'] and digest(path) == rows[name]['sha256'],
                'oss-verdict input differs from its receipt')
        files[name] = rows[name]['sha256']
    return {'directory': root / 'artifacts',
            'identity': {'commit': build['source']['commit_sha'], 'build': build['id'],
                         'receipt_sha256': hashlib.sha256(receipt_bytes).hexdigest(), 'files': files}}


def settings():
    names = ('EXECUTION_PROFILE', 'SANDBOX_BACKEND', 'MODEL_PROVIDER', 'MODEL_ID', 'CONTEXT_WINDOW_TOKENS')
    values = {name: os.environ[name] for name in names}
    require(values['EXECUTION_PROFILE'] in {'studio', 'local'}
            and values['SANDBOX_BACKEND'] in {'docker', 'process', 'ax', 'openshell'}
            and values['MODEL_PROVIDER'] in {'openai', 'chatgpt', 'anthropic', 'openrouter', 'tuara', 'vertex', 'bedrock'}
            and re.fullmatch(r'[A-Za-z0-9_./-]{1,128}', values['MODEL_ID'])
            and 4096 <= int(values['CONTEXT_WINDOW_TOKENS']) <= 2000000, 'Invalid Agent execution settings')
    return values


def build(inputs, identity, output, cache, artifacts=None, target=None, recipe=None):
    values = settings()
    delivered = verdict(artifacts, target)
    compiler = subprocess.check_output(['rustc', '-vV'], text=True)
    sdk_heads = subprocess.check_output(['git', 'bundle', 'list-heads', str(inputs / 'sdk.bundle'), 'HEAD'], text=True).split()
    require(len(sdk_heads) == 2 and re.fullmatch('[a-f0-9]{40}', sdk_heads[0]), 'SDK bundle must contain its exact HEAD')
    key = {'source': identity, 'sdk_commit': sdk_heads[0], 'compiler': compiler,
           'platform': [platform.system(), 'aarch64' if target else platform.machine()], 'configuration': values}
    # Only a build given oss-verdict names it, so every other build keeps its identity.
    if delivered is not None:
        key['oss_verdict'] = delivered['identity']
    identifier = hashlib.sha256(json.dumps(key, sort_keys=True).encode()).hexdigest()
    # Each execution configuration keeps its own stage and Cargo target directory,
    # keyed only on its settings, never on the commit. Projects with different
    # settings then never wait on each other's build-directory lock, and the stable
    # stage path the binary records always matches the target that linked it.
    # The commit reaches the package only in manifest.json, bin/system-agent.revision
    # and the build receipt, never in the executable.
    configuration = hashlib.sha256(json.dumps(values, sort_keys=True).encode()).hexdigest()[:16]
    if target:
        configuration += '-' + target
    root = cache / 'managed-agent' / identifier
    root.mkdir(parents=True, exist_ok=True)
    with (root / 'build.lock').open('a') as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        completed = root / 'completed'
        if not completed.exists():
            with tempfile.TemporaryDirectory(prefix='build-', dir=root) as temporary:
                attempt = Path(temporary)
                source, sdk = prepare(inputs, identity, attempt, recipe)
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
                                '--stage-dir', str(cache / ('agent-stage-' + configuration)),
                                *(['--target', target] if target else []),
                                *(['--verdict', str(delivered['directory'])] if delivered is not None else [])],
                               cwd=source, env=env, check=True)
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
    parser.add_argument('--target', choices=['aarch64-unknown-linux-gnu'])
    parser.add_argument('--inputs', type=Path, default=os.environ.get('RELEASE_SOURCE_INPUTS'))
    parser.add_argument('--identity', default=os.environ.get('RELEASE_SOURCE_IDENTITY'))
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--cache', type=Path, default=os.environ.get('CARGO_TARGET_DIR'))
    parser.add_argument('--artifact-inputs', type=Path, default=os.environ.get('RELEASE_ARTIFACT_INPUTS'),
                        help='verified artifact inputs; an oss-verdict input is delivered in the sandbox agent')
    args = parser.parse_args()
    require(args.inputs is not None and args.identity is not None and args.cache is not None, 'Verified source inputs and cache are required')
    follows = recipe(platform.system(), args.target)
    try:
        build(args.inputs.resolve(), json.loads(args.identity), args.output.resolve(), args.cache.resolve(),
              args.artifact_inputs.resolve() if args.artifact_inputs is not None else None, args.target, follows)
    except (OSError, subprocess.CalledProcessError) as error:
        if not follows:
            raise
        raise SystemExit(f'{error}\n{unlisted(follows)}') from error


if __name__ == '__main__':
    main()
