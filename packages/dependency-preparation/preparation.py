#!/usr/bin/env python3
"""Discover, prepare and restore project-scoped dependency caches.

Discovery reads source files only. Preparation runs inside an isolated target
container. Restoration accepts only authenticated, verified build artifacts and
runs before the thread starts any package manager.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform as host_platform
from pathlib import Path, PurePosixPath
import re
import shutil
import signal
import stat
import subprocess
import sys
import tarfile
import tempfile
import time
import tomllib
from urllib.parse import urlsplit

SCHEMA_VERSION = 1
MAX_ARCHIVE_BYTES = 2 * 1024**3
MAX_EXPANDED_BYTES = 8 * 1024**3
MAX_FILES = 200_000
MAX_INPUT_BYTES = 16 * 1024**2
EXCLUDED = {'.git', '.venv', 'venv', 'node_modules', 'target', '.cache', '__pycache__', 'dist', 'build'}
DEFAULT_TOOLS = {'python': '3.15.2', 'uv': '0.13.7', 'node': '26.13.0', 'npm': '11.20.0',
                 'pnpm': '12.16.1', 'yarn': '4.18.1', 'bun': '1.4.4', 'rust': '1.99.1', 'go': '1.27.3'}
CACHE_ROOTS = {
    'uv': ['.cache/uv'],
    'pip': ['.cache/pip'],
    'npm': ['.npm/_cacache'],
    'pnpm': ['.pnpm-store', '.cache/pnpm'],
    'yarn': ['.yarn/berry/cache'],
    'bun': ['.bun/install/cache'],
    'cargo': ['.cargo/registry/cache', '.cargo/registry/index', '.cargo/git/db', '.cache/sccache'],
    'go': ['go/pkg/mod', '.cache/go-build'],
}
ENVIRONMENT = {
    'XDG_CACHE_HOME': '/sandbox/.cache',
    'CARGO_HOME': '/sandbox/.cargo', 'RUSTUP_HOME': '/sandbox/.rustup',
    'GOPATH': '/sandbox/go', 'GOMODCACHE': '/sandbox/go/pkg/mod', 'GOCACHE': '/sandbox/.cache/go-build',
    'UV_CACHE_DIR': '/sandbox/.cache/uv', 'UV_PYTHON_INSTALL_DIR': '/sandbox/.local/share/uv/python',
    'PIP_CACHE_DIR': '/sandbox/.cache/pip', 'PIP_FIND_LINKS': '/sandbox/.cache/pip/wheels', 'npm_config_cache': '/sandbox/.npm',
    'COREPACK_HOME': '/sandbox/.corepack', 'NVM_DIR': '/sandbox/.nvm',
    'BUN_INSTALL_CACHE_DIR': '/sandbox/.bun/install/cache', 'PNPM_STORE_DIR': '/sandbox/.pnpm-store', 'npm_config_store_dir': '/sandbox/.pnpm-store',
    'YARN_GLOBAL_FOLDER': '/sandbox/.yarn/berry', 'YARN_ENABLE_GLOBAL_CACHE': 'true',
    'SCCACHE_DIR': '/sandbox/.cache/sccache', 'SCCACHE_CACHE_SIZE': '1G',
    'SCCACHE_BASEDIRS': '/sandbox', 'SCCACHE_SERVER_UDS': '/sandbox/.sccache.sock', 'CARGO_INCREMENTAL': '0', 'UV_LINK_MODE': 'hardlink',
}


def canonical(value):
    return json.dumps(value, sort_keys=True, separators=(',', ':'), ensure_ascii=True).encode()


def digest_file(path, deadline=None):
    result = hashlib.sha256()
    with Path(path).open('rb') as stream:
        while block := stream.read(1024 * 1024):
            check_deadline(deadline)
            result.update(block)
    return result.hexdigest()


def check_deadline(deadline):
    if deadline is not None and time.monotonic() >= deadline:
        raise TimeoutError('Dependency restoration exceeded its startup allowance')


def relative_path(value):
    path = PurePosixPath(value)
    if not isinstance(value, str) or not value or path.is_absolute() or '..' in path.parts or '\\' in value:
        raise ValueError('Invalid relative dependency path')
    if str(path) != value and value != '.':
        raise ValueError('Dependency paths must be canonical')
    return path


def source_file(root, relative):
    relative_path(relative)
    path = root / relative
    if path.is_symlink() or not path.is_file() or not path.resolve().is_relative_to(root):
        raise ValueError(f'Input is not a repository file: {relative}')
    if path.stat().st_size > MAX_INPUT_BYTES:
        raise ValueError(f'Dependency input exceeds the size limit: {relative}')
    return path


def read_json(path):
    with Path(path).open('rb') as stream:
        return json.load(stream)


def source_paths(root):
    for current, directories, names in os.walk(root, followlinks=False):
        directories[:] = sorted(name for name in directories
                                if name not in EXCLUDED and not (Path(current) / name).is_symlink())
        for name in sorted(names):
            path = Path(current) / name
            if not path.is_symlink() and path.is_file():
                yield path.relative_to(root).as_posix()


def runtime_identity(runtime):
    if runtime.get('platform') not in ('linux/amd64', 'linux/arm64'):
        raise ValueError('Preparation requires a supported Linux platform')
    base = runtime.get('base_image', '')
    implementation = runtime.get('implementation', runtime.get('implementation_sha256', ''))
    if not re.fullmatch(r'(?:[^\s]+@)?sha256:[0-9a-f]{64}', base):
        raise ValueError('Preparation requires an immutable base image digest')
    if not re.fullmatch(r'[0-9a-f]{64}', implementation):
        raise ValueError('Preparation requires the installed implementation digest')
    supplied = runtime.get('toolchains', {})
    if not isinstance(supplied, dict) or any(key not in DEFAULT_TOOLS or not isinstance(value, str)
                                           or not re.fullmatch(r'[0-9][0-9A-Za-z.+_-]{0,100}', value)
                                           for key, value in supplied.items()):
        raise ValueError('Invalid target toolchain versions')
    name = runtime.get('repository_name', 'repository')
    if not re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9._-]{0,127}', name):
        raise ValueError('Invalid thread repository directory')
    return {'platform': runtime['platform'], 'base_image': base, 'implementation': implementation,
            'repository_name': name, 'toolchains': {**DEFAULT_TOOLS, **supplied}}


def nearest_file(root, workspace, names):
    current = root / workspace
    while current.is_relative_to(root):
        for name in names:
            path = current / name
            if path.is_file():
                return path
        if current == root:
            break
        current = current.parent
    return None


def pinned_requirements(root, requirements, seen=None):
    seen = set() if seen is None else seen
    relative = requirements.relative_to(root).as_posix()
    if relative in seen:
        return seen
    seen.add(relative)
    content = source_file(root, relative).read_text().replace('\\\n', ' ')
    for line in content.splitlines():
        line = line.strip()
        if not line or line.startswith('#'):
            continue
        reference = re.fullmatch(r'(?:-r|--requirement|-c|--constraint)\s+(.+)', line)
        if reference:
            referenced = (requirements.parent / reference[1]).resolve()
            if not referenced.is_relative_to(root):
                raise ValueError('Requirements include a path outside the repository')
            pinned_requirements(root, referenced, seen)
        elif not re.match(r'^[A-Za-z0-9][A-Za-z0-9_.-]*(?:\[[A-Za-z0-9_,.-]+\])?==[A-Za-z0-9_.+!-]+(?:\s|;|$)', line):
            raise ValueError('Requirements must pin every package with == and use repository-local includes')
    return seen


def dependency_inputs(root, workspace, manager, paths):
    """Conservatively include manifests and local path dependency source trees."""
    if manager == 'go':
        return set()
    directory = root / workspace
    under = lambda name: (root / name).is_relative_to(directory)
    manifests = {'Cargo.toml'} if manager == 'cargo' else {'pyproject.toml'} if manager in ('uv', 'pip') else {'package.json'}
    inputs = {name for name in paths if under(name) and Path(name).name in manifests}
    local_roots = set()
    if manager == 'cargo':
        # Workspace members' manifests determine dependency resolution and features.
        for name in sorted(inputs):
            data = tomllib.loads(source_file(root, name).read_text())
            def collect(value):
                if isinstance(value, dict):
                    if isinstance(value.get('path'), str):
                        candidate = (root / name).parent / value['path']
                        if candidate.is_dir():
                            local_roots.add(candidate.resolve())
                    for child in value.values():
                        collect(child)
                elif isinstance(value, list):
                    for child in value:
                        collect(child)
            collect(data)
        inputs.update(name for name in paths if under(name) and Path(name).name == 'build.rs')
    elif manager in ('uv', 'pip'):
        for name in sorted(inputs):
            data = tomllib.loads(source_file(root, name).read_text())
            for value in data.get('tool', {}).get('uv', {}).get('sources', {}).values():
                for entry in value if isinstance(value, list) else [value]:
                    if isinstance(entry, dict) and 'path' in entry:
                        local_roots.add(((root / name).parent / entry['path']).resolve())
    else:
        for name in sorted(inputs):
            data = read_json(source_file(root, name))
            for group in ('dependencies', 'devDependencies', 'optionalDependencies'):
                for dependency_name, value in data.get(group, {}).items():
                    if isinstance(value, str) and value.startswith(('file:', 'link:')):
                        local_roots.add(((root / name).parent / value.split(':', 1)[1]).resolve())
                    elif isinstance(value, str) and value.startswith('workspace:'):
                        local = value.split(':', 1)[1]
                        if local.startswith(('.', '/')):
                            local_roots.add(((root / name).parent / local).resolve())
                        else:
                            for candidate in inputs:
                                if read_json(source_file(root, candidate)).get('name') == dependency_name:
                                    local_roots.add((root / candidate).parent.resolve())
    for local in local_roots:
        if not local.is_relative_to(root):
            raise ValueError('Local dependencies outside the repository require ordinary installation')
        inputs.update(name for name in paths if (root / name).is_relative_to(local))
    return inputs


def locked_git_dependencies(root, lock, manager):
    """Only immutable HTTPS Git sources can enter the authorized bundle broker."""
    path = root / lock
    if manager == 'uv':
        values = [p.get('source', {}).get('git', '')
                  for p in tomllib.loads(path.read_text()).get('package', [])]
    elif manager == 'cargo':
        values = [p.get('source', '') for p in tomllib.loads(path.read_text()).get('package', [])
                  if p.get('source', '').startswith('git+')]
    elif manager in ('npm', 'pnpm', 'yarn', 'bun'):
        if path.suffix == '.lockb':
            raise ValueError('Binary Bun locks require migration to the text bun.lock format')
        text = path.read_text()
        values = re.findall(r'(?:git\+https?://|git\+ssh://|git://|git@)[^\s"\'<>]+', text)
    else:
        values = []
    dependencies = {}
    for value in filter(None, values):
        value = value.removeprefix('git+')
        parsed = urlsplit(value)
        commit = parsed.fragment.removeprefix('commit=')
        if (parsed.scheme != 'https' or not parsed.hostname or parsed.username or parsed.password
                or not re.fullmatch(r'[0-9a-f]{40}|[0-9a-f]{64}', commit)):
            raise ValueError('Git dependencies require credential-free HTTPS URLs and full immutable commit pins')
        remote = parsed._replace(query='', fragment='').geturl()
        identity = hashlib.sha256((remote + '#' + commit).encode()).hexdigest()[:24]
        dependencies[identity] = {'input': 'dependency-' + identity, 'remote': remote, 'commit': commit}
    return [dependencies[key] for key in sorted(dependencies)]


def discover(repository, runtime):
    root = Path(repository).resolve(strict=True)
    runtime = runtime_identity(runtime)
    paths = list(source_paths(root))
    available = set(paths)
    preparations, unsupported = [], []
    locks = {'uv.lock': ('python', 'uv'), 'package-lock.json': ('node', 'npm'),
             'npm-shrinkwrap.json': ('node', 'npm'), 'pnpm-lock.yaml': ('node', 'pnpm'),
             'yarn.lock': ('node', 'yarn'), 'bun.lock': ('node', 'bun'), 'bun.lockb': ('node', 'bun'),
             'Cargo.lock': ('rust', 'cargo'), 'go.sum': ('go', 'go')}
    candidates = [(name, *locks[Path(name).name]) for name in paths if Path(name).name in locks]
    candidates.extend((name, 'python', 'pip') for name in paths
                      if Path(name).name == 'requirements.txt' and str(Path(name).with_name('uv.lock')) not in available)
    seen = set()
    for lock, ecosystem, manager in candidates:
        workspace = Path(lock).parent.as_posix()
        identity = (workspace, ecosystem)
        if identity in seen:
            preparations = [item for item in preparations if (item['workspace'], item['ecosystem']) != identity]
            unsupported.append({'workspace': workspace, 'ecosystem': ecosystem, 'reason': 'Multiple dependency lockfiles are ambiguous'})
            continue
        seen.add(identity)
        try:
            inputs = dependency_inputs(root, workspace, manager, paths)
            inputs.add(lock)
            directory = root / workspace
            toolchain = {ecosystem: runtime['toolchains'][ecosystem]}
            if manager in ('uv', 'pip'):
                pin = nearest_file(root, workspace, ('.python-version',))
                if pin:
                    toolchain['python'] = pin.read_text().strip()
                    inputs.add(pin.relative_to(root).as_posix())
                if manager == 'pip':
                    inputs.update(pinned_requirements(root, root / lock))
                elif not (directory / 'pyproject.toml').is_file():
                    raise ValueError('uv.lock requires pyproject.toml')
                else:
                    for package in tomllib.loads((root / lock).read_text()).get('package', []):
                        source = package.get('source', {})
                        local = source.get('editable', source.get('directory'))
                        if local and local != '.':
                            dependency = (directory / local).resolve()
                            if not dependency.is_relative_to(root):
                                raise ValueError('Python dependency leaves the repository')
                            inputs.update(name for name in paths if (root / name).is_relative_to(dependency))
                toolchain['uv'] = runtime['toolchains']['uv']
            elif manager == 'cargo':
                if not (directory / 'Cargo.toml').is_file():
                    raise ValueError('Cargo.lock requires Cargo.toml')
                pin = nearest_file(root, workspace, ('rust-toolchain.toml', 'rust-toolchain'))
                if pin:
                    toolchain['rust'] = (tomllib.loads(pin.read_text())['toolchain']['channel']
                                         if pin.suffix == '.toml' else pin.read_text().strip())
                    inputs.add(pin.relative_to(root).as_posix())
                inputs.update(name for name in paths if Path(name).parts[-2:] == ('.cargo', 'config.toml'))
            elif manager == 'go':
                if not (directory / 'go.mod').is_file():
                    raise ValueError('go.sum requires go.mod')
                inputs.add((directory / 'go.mod').relative_to(root).as_posix())
                module = (directory / 'go.mod').read_text()
                pin = re.search(r'^toolchain\s+go(\S+)', module, re.M)
                if pin:
                    toolchain['go'] = pin[1]
                # Local replacements may change independently of the module lock.
                for local in re.findall(r'=>\s+(\.{1,2}/[^\s)]+)', module):
                    dependency = (directory / local).resolve()
                    if not dependency.is_relative_to(root):
                        raise ValueError('Go replacement leaves the repository')
                    inputs.update(name for name in paths if (root / name).is_relative_to(dependency))
                work = nearest_file(root, workspace, ('go.work',))
                if work:
                    inputs.add(work.relative_to(root).as_posix())
                    if work.with_suffix('.work.sum').is_file():
                        inputs.add(work.with_suffix('.work.sum').relative_to(root).as_posix())
                    in_use = False
                    for line in work.read_text().splitlines():
                        line = line.split('//', 1)[0].strip()
                        if line.startswith('use '):
                            line = line[4:].strip()
                            in_use = line == '('
                            if in_use:
                                continue
                        elif not in_use:
                            continue
                        if line == ')':
                            in_use = False
                            continue
                        if line:
                            dependency = (work.parent / line.strip('"')).resolve()
                            if not dependency.is_relative_to(root):
                                raise ValueError('Go workspace dependency leaves the repository')
                            if dependency != directory:
                                inputs.update(name for name in paths if (root / name).is_relative_to(dependency))
            else:
                manifest = directory / 'package.json'
                if not manifest.is_file():
                    raise ValueError('Node lockfile requires package.json')
                selected = read_json(manifest).get('packageManager', '')
                if selected:
                    match = re.fullmatch(r'(npm|pnpm|yarn|bun)@([0-9][0-9A-Za-z.+_-]*)', selected)
                    if not match or match[1] != manager:
                        raise ValueError('packageManager does not match the selected lockfile')
                    toolchain[manager] = match[2].split('+sha', 1)[0]
                else:
                    toolchain[manager] = runtime['toolchains'][manager]
                pin = nearest_file(root, workspace, ('.nvmrc', '.node-version'))
                if pin:
                    toolchain['node'] = pin.read_text().strip().removeprefix('v')
                    inputs.add(pin.relative_to(root).as_posix())
                inputs.update(name for name in paths if (root / name).is_relative_to(directory)
                              and Path(name).name in ('pnpm-workspace.yaml', '.yarnrc.yml', '.npmrc'))
            for value in toolchain.values():
                if not re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+(?:[-+][0-9A-Za-z.-]+)?', value):
                    raise ValueError('Toolchain must pin a full major.minor.patch version')
            hashes = {name: digest_file(source_file(root, name)) for name in sorted(inputs)}
            descriptor = {'schema_version': SCHEMA_VERSION, 'ecosystem': ecosystem, 'manager': manager,
                          'workspace': workspace, 'inputs': hashes, 'toolchain': toolchain, 'runtime': runtime,
                          'git_dependencies': locked_git_dependencies(root, lock, manager)}
            descriptor['fingerprint'] = hashlib.sha256(canonical(descriptor)).hexdigest()
            preparations.append(descriptor)
        except (ValueError, KeyError, TypeError, AttributeError, OSError) as error:
            unsupported.append({'workspace': workspace, 'ecosystem': ecosystem, 'reason': str(error)})
    for name in paths:
        ecosystem = {'Cargo.toml': 'rust', 'pyproject.toml': 'python', 'package.json': 'node', 'go.mod': 'go'}.get(Path(name).name)
        if ecosystem and not any(item['ecosystem'] == ecosystem and (root / name).is_relative_to(root / item['workspace'])
                                 for item in preparations) and (Path(name).parent.as_posix(), ecosystem) not in seen:
            unsupported.append({'workspace': Path(name).parent.as_posix(), 'ecosystem': ecosystem,
                                'reason': 'No supported reproducible dependency lockfile'})
    return {'schema_version': SCHEMA_VERSION, 'preparations': preparations, 'unsupported': unsupported}


def select(repository, runtime, selection):
    candidates = discover(repository, runtime)['preparations']
    for candidate in candidates:
        if all(candidate[key] == selection.get(key) for key in ('workspace', 'ecosystem', 'fingerprint')):
            return candidate
    raise ValueError('Prepared dependencies do not match the checkout and runtime')


def run(arguments, cwd, environment):
    subprocess.run(arguments, cwd=cwd, env=environment, check=True, timeout=3300, stdout=sys.stderr)


def git_mirrors(source_inputs, dependencies, environment):
    """Map only controller-authorized bundles to their original dependency URLs."""
    if not dependencies:
        return
    if source_inputs is None:
        raise ValueError('Private dependencies require authorized source bundles')
    source_inputs = Path(source_inputs).resolve(strict=True)
    count = 0
    for dependency in dependencies:
        name, remote, commit = dependency['input'], dependency['remote'], dependency['commit']
        parsed = urlsplit(remote)
        if (not re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9_-]{0,63}', name)
                or not re.fullmatch(r'[0-9a-f]{40}|[0-9a-f]{64}', commit)
                or parsed.scheme != 'https' or not parsed.hostname or parsed.username
                or parsed.password or parsed.query or parsed.fragment):
            raise ValueError('Invalid authorized dependency bundle binding')
        bundle = source_inputs / (name + '.bundle')
        identity = read_json(source_inputs / (name + '.json'))
        if identity['commit_sha'] != commit or bundle.is_symlink() or not bundle.is_file():
            raise ValueError('Dependency bundle differs from the authorized revision')
        mirror = Path('/sandbox/.preparation-git') / name
        mirror.parent.mkdir(parents=True, exist_ok=True)
        run(['git', 'init', '--bare', str(mirror)], source_inputs, environment)
        (mirror / 'shallow').write_text(commit + '\n')
        run(['git', '-C', str(mirror), 'fetch', str(bundle), '+refs/*:refs/*'], source_inputs, environment)
        environment['GIT_CONFIG_KEY_' + str(count)] = 'url.file://' + str(mirror) + '.insteadOf'
        environment['GIT_CONFIG_VALUE_' + str(count)] = remote
        count += 1
    environment['GIT_CONFIG_COUNT'] = str(count)
    environment['CARGO_NET_GIT_FETCH_WITH_CLI'] = 'true'


def seed_toolchains():
    """Use the same read-only standard-image seeds as a fresh thread."""
    seed = Path('/usr/local/share/system-minion/seed/.corepack')
    if seed.is_dir() and not Path('/sandbox/.corepack').exists():
        shutil.copytree(seed, '/sandbox/.corepack', symlinks=True)
    installed = Path('/usr/local/toolchains/rust/rustup/toolchains')
    if installed.is_dir():
        destination = Path('/sandbox/.rustup/toolchains')
        destination.mkdir(parents=True, exist_ok=True)
        for toolchain in installed.iterdir():
            target = destination / toolchain.name
            if not target.exists():
                target.symlink_to(toolchain, target_is_directory=True)


def prepare(repository, runtime, selection, output, source_inputs=None, git_dependencies=None):
    repository = Path(repository).resolve(strict=True)
    if not repository.is_relative_to('/sandbox/repos'):
        raise ValueError('Preparation must run at the thread repository path under /sandbox/repos')
    descriptor = select(repository, runtime, selection)
    seed_toolchains()
    Path('/sandbox/.coding/home').mkdir(parents=True, exist_ok=True)
    environment = {**os.environ, **ENVIRONMENT, 'HOME': '/sandbox/.coding/home', 'PIP_DISABLE_PIP_VERSION_CHECK': '1'}
    git_mirrors(source_inputs, git_dependencies, environment)
    directory = repository / descriptor['workspace']
    cargo_defaults = Path('/usr/local/share/system-minion/cargo-config.toml')
    cargo_config = Path('/sandbox/.cargo/config.toml')
    if cargo_defaults.is_file() and not cargo_config.exists():
        cargo_config.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(cargo_defaults, cargo_config)
    manager, versions = descriptor['manager'], descriptor['toolchain']
    if manager in ('uv', 'pip'):
        run(['uv', 'python', 'install', versions['python']], directory, environment)
        if manager == 'uv':
            run(['uv', 'sync', '--frozen', '--all-groups', '--no-install-project', '--python', versions['python']], directory, environment)
        else:
            run(['uv', 'venv', '--seed', '--python', versions['python'], '/sandbox/.preparation-venv'], directory, environment)
            run(['/sandbox/.preparation-venv/bin/python', '-m', 'pip', 'wheel', '--no-deps',
                 '--wheel-dir', '/sandbox/.cache/pip/wheels', '-r', str(directory / 'requirements.txt')], directory, environment)
            # Refuse incomplete requirement sets instead of resolving unpinned transitive packages.
            run(['/sandbox/.preparation-venv/bin/python', '-m', 'pip', 'install', '--dry-run',
                 '--no-index', '--only-binary=:all:', '-r', str(directory / 'requirements.txt')], directory, environment)
    elif manager == 'cargo':
        if shutil.which('sccache') is None:
            raise ValueError('The standard image must supply sccache for Rust dependency preparation')
        environment.update(RUSTUP_TOOLCHAIN=versions['rust'], RUSTC_WRAPPER=shutil.which('sccache'))
        run(['rustup', 'set', 'auto-self-update', 'disable'], directory, environment)
        run(['rustup', 'toolchain', 'install', versions['rust'], '--profile', 'minimal'], directory, environment)
        run(['cargo', 'test', '--workspace', '--all-targets', '--no-run', '--locked'], directory, environment)
        run(['sccache', '--stop-server'], directory, environment)
    elif manager == 'go':
        environment['GOTOOLCHAIN'] = 'go' + versions['go']
        run(['go', 'mod', 'download', 'all'], directory, environment)
        run(['go', 'test', '-exec', '/bin/true', './...'], directory, environment)
    else:
        if versions['node'] != descriptor['runtime']['toolchains']['node']:
            run(['nvm', 'install', versions['node']], directory, environment)
            environment['PATH'] = f"/sandbox/.nvm/versions/node/v{versions['node']}/bin:" + environment['PATH']
        if manager in ('pnpm', 'yarn'):
            run(['corepack', 'prepare', f"{manager}@{versions[manager]}", '--activate'], directory, environment)
        elif versions[manager] != descriptor['runtime']['toolchains'][manager]:
            raise ValueError(f'The requested {manager} version requires ordinary installation')
        commands = {
            'npm': ['npm', 'ci', '--ignore-scripts', '--no-audit', '--no-fund'],
            'pnpm': ['pnpm', 'install', '--frozen-lockfile', '--ignore-scripts', '--store-dir', '/sandbox/.pnpm-store'],
            'yarn': ['yarn', 'install', '--immutable', '--mode=skip-build'],
            'bun': ['bun', 'install', '--frozen-lockfile', '--ignore-scripts'],
        }
        if manager == 'yarn' and versions['yarn'].split('.')[0] == '1':
            commands['yarn'] = ['yarn', 'install', '--frozen-lockfile', '--ignore-scripts',
                                '--cache-folder', '/sandbox/.yarn/berry/cache']
        run(commands[manager], directory, environment)
    return pack(Path('/sandbox'), descriptor, Path(output))


def cache_files(sandbox, roots):
    """Materialize internal cache links while refusing paths outside that cache."""
    for root in roots:
        directory = sandbox / root
        if not directory.exists():
            continue
        if directory.is_symlink():
            raise ValueError('Cache root cannot be a symlink')
        boundary = directory.resolve()
        pending = [(directory, PurePosixPath(root), frozenset())]
        while pending:
            current, relative, ancestors = pending.pop()
            resolved = current.resolve()
            if not resolved.is_relative_to(boundary) or resolved in ancestors:
                raise ValueError('Cache link escapes its root or forms a cycle')
            ancestors = ancestors | {resolved}
            for entry in sorted(current.iterdir()):
                name = entry.name
                entry_name = relative / name
                # pnpm's project registry points at active checkouts, not reusable package data.
                if root == '.pnpm-store' and len(entry_name.parts) == 3 and re.fullmatch(r'v[0-9]+', entry_name.parts[1]) and name == 'projects':
                    continue
                target = entry.resolve()
                if not target.is_relative_to(boundary):
                    raise ValueError('Cache link escapes its root')
                git_cache = root == '.cargo/git/db' or 'git-v0' in entry_name.parts or '.git' in entry_name.parts
                if name in ('credentials', 'credentials.toml', '.npmrc', '.netrc'):
                    continue
                if git_cache and ('hooks' in entry_name.parts or name == 'config'):
                    continue
                if entry.is_dir():
                    pending.append((entry, entry_name, ancestors))
                elif entry.is_file() and stat.S_ISREG(entry.stat().st_mode):
                    yield entry, entry_name.as_posix()


def pack(sandbox, descriptor, output):
    output.mkdir(parents=True, exist_ok=True)
    archive = output / 'dependencies.tar.gz'
    roots = CACHE_ROOTS[descriptor['manager']]
    total, count = 0, 0
    try:
        with tarfile.open(archive, 'w:gz', compresslevel=1) as tar:
            for path, relative in cache_files(sandbox, roots):
                total += path.stat().st_size
                count += 1
                if total > MAX_EXPANDED_BYTES or count > MAX_FILES:
                    raise ValueError('Dependency cache exceeds the expanded artifact limit')
                info = tarfile.TarInfo(relative)
                metadata = path.stat()
                info.size = metadata.st_size
                info.mode = metadata.st_mode
                info.mtime = int(metadata.st_mtime)
                info.uid = info.gid = 0
                info.uname = info.gname = ''
                info.mode = 0o755 if info.mode & 0o111 else 0o644
                with path.open('rb') as stream:
                    tar.addfile(info, stream)
                if archive.stat().st_size > MAX_ARCHIVE_BYTES:
                    raise ValueError('Dependency cache exceeds the artifact transfer limit')
        size = archive.stat().st_size
        if size > MAX_ARCHIVE_BYTES:
            raise ValueError('Dependency cache exceeds the artifact transfer limit')
        manifest = {**descriptor, 'cache_roots': roots,
                    'archive': {'sha256': digest_file(archive), 'size': size, 'unpacked_size': total, 'files': count}}
        (output / 'manifest.json').write_bytes(canonical(manifest) + b'\n')
        return manifest
    except BaseException:
        archive.unlink(missing_ok=True)
        raise


def safe_parent(root, relative):
    path = root
    for part in relative.parts:
        path /= part
        try:
            path.mkdir(mode=0o700)
        except FileExistsError:
            if path.is_symlink() or not path.is_dir():
                raise ValueError('Cache destination traverses a non-directory or symlink')
    return path


def atomic_install(operation, destination, directory, journal):
    # Register successful atomic installs before a startup-alarm exception can interrupt us.
    previous = signal.pthread_sigmask(signal.SIG_BLOCK, {signal.SIGALRM})
    try:
        operation()
        journal.append((destination, directory))
    finally:
        signal.pthread_sigmask(signal.SIG_SETMASK, previous)


def restore(repository, runtime, manifest, archive, sandbox='/sandbox', timeout=30):
    deadline = time.monotonic() + min(max(float(timeout), 0.001), 30)
    descriptor = select(repository, runtime, manifest)
    roots = CACHE_ROOTS[descriptor['manager']]
    if manifest.get('cache_roots') != roots:
        raise ValueError('Artifact contains unexpected cache roots')
    expected = manifest['archive']
    archive = Path(archive)
    if archive.is_symlink() or not archive.is_file() or archive.stat().st_size != expected['size'] or expected['size'] > MAX_ARCHIVE_BYTES:
        raise ValueError('Dependency artifact has an invalid size or file type')
    if digest_file(archive, deadline) != expected['sha256']:
        raise ValueError('Dependency artifact digest differs from its receipt')
    sandbox = Path(sandbox)
    if sandbox.is_symlink():
        raise ValueError('Sandbox root cannot be a symlink')
    sandbox = sandbox.resolve(strict=True)
    total, count, seen = 0, 0, set()
    with tempfile.TemporaryDirectory(prefix='.dependency-restore-', dir=sandbox) as temporary:
        staging = Path(temporary)
        with tarfile.open(archive, 'r:gz') as tar:
            for member in tar:
                check_deadline(deadline)
                relative = relative_path(member.name)
                if not member.isfile() or member.name in seen or not any(relative.is_relative_to(root) for root in map(PurePosixPath, roots)):
                    raise ValueError('Dependency archive contains unsafe or duplicate entries')
                seen.add(member.name)
                total += member.size
                count += 1
                if total > min(expected['unpacked_size'], MAX_EXPANDED_BYTES) or count > MAX_FILES:
                    raise ValueError('Dependency archive exceeds its verified expanded size')
                parent = safe_parent(staging, relative.parent)
                with tar.extractfile(member) as source, (parent / relative.name).open('xb') as target:
                    while block := source.read(1024 * 1024):
                        check_deadline(deadline)
                        target.write(block)
                os.chmod(parent / relative.name, 0o755 if member.mode & 0o111 else 0o644)
        if total != expected['unpacked_size'] or count != expected['files']:
            raise ValueError('Dependency archive inventory differs from its manifest')
        journal = []
        try:
            for root in roots:
                check_deadline(deadline)
                source = staging / root
                if not source.exists():
                    continue
                parent = safe_parent(sandbox, PurePosixPath(root).parent)
                destination = parent / PurePosixPath(root).name
                if destination.is_symlink():
                    raise ValueError('Cache destination is a symlink')
                if not destination.exists():
                    atomic_install(lambda: os.rename(source, destination), destination, True, journal)
                    continue
                if not destination.is_dir():
                    raise ValueError('Cache destination is not a directory')
                for path, relative in cache_files(staging, [root]):
                    check_deadline(deadline)
                    target = safe_parent(sandbox, PurePosixPath(relative).parent) / path.name
                    try:
                        atomic_install(lambda: os.link(path, target, follow_symlinks=False), target, False, journal)
                    except FileExistsError:
                        if target.is_symlink() or not target.is_file():
                            raise ValueError('Existing cache entry is not a regular file')
            check_deadline(deadline)
        except BaseException:
            # Roll back only entries created by this initialization, preserving existing caches.
            for path, directory in reversed(journal):
                if directory:
                    shutil.rmtree(path)
                else:
                    path.unlink(missing_ok=True)
            raise
        return {'status': 'reused', 'fingerprint': descriptor['fingerprint'], 'files': count, 'bytes': total}


def restored_before(status_file):
    """Builds this sandbox's disk already holds, by build ID, from its last boot's status.

    A woken sandbox keeps its disk, so a build restored then is still in place: restoring
    it again only verifies and unpacks the same archive (seconds on every wake). The file is
    the sandbox's own; a wrong one can only skip a restore, which the package manager
    then makes up by installing normally."""
    try:
        status = read_json(status_file)
        return {item['build_id']: item for item in status.get('preparations', [])
                if isinstance(item, dict) and item.get('status') == 'reused'
                and re.fullmatch(r'[0-9a-f]{64}', str(item.get('build_id', '')))}
    except (OSError, ValueError, TypeError, AttributeError):
        return {}


def restore_boot(boot, sandbox='/sandbox'):
    """Consume only owner-staged artifacts before any thread coding process starts."""
    boot, sandbox = Path(boot), Path(sandbox)
    status_file = sandbox / '.system-minion/dependency-preparation.json'
    previous = restored_before(status_file)
    results = []
    try:
        index_path = boot / 'index.json'
        if not index_path.is_file():
            raise ValueError('No prepared dependency artifacts are available for this thread')
        if index_path.is_symlink() or index_path.stat().st_size > 8 * 1024**2:
            raise ValueError('Invalid dependency boot index')
        allowance = float((boot / 'remaining-seconds').read_text().strip())
        if not 0 < allowance <= 30:
            raise ValueError('Invalid remaining dependency startup allowance')
        deadline = time.time() + allowance
        remaining = min(30, deadline - time.time())
        if remaining <= 0:
            raise TimeoutError('Dependency startup allowance has expired')
        expected_base = (boot / 'base-image').read_text().strip()
        machine = {'aarch64': 'arm64', 'arm64': 'arm64', 'x86_64': 'amd64'}.get(host_platform.machine())
        if host_platform.system() != 'Linux' or machine is None:
            raise ValueError('Prepared dependencies require a supported Linux sandbox')
        index = read_json(index_path)
        if not isinstance(index, list) or len(index) > 128:
            raise ValueError('Invalid dependency boot entries')
        for item in index:
            build_id = item.get('build_id', '') if isinstance(item, dict) else ''
            try:
                remaining = min(30, deadline - time.time())
                if remaining <= 0:
                    raise TimeoutError('Dependency startup allowance has expired')
                if not re.fullmatch(r'[0-9a-f]{64}', build_id):
                    raise ValueError('Invalid dependency build identity')
                request = item['preparation']
                runtime = runtime_identity(request['runtime'])
                if runtime['base_image'] != expected_base or runtime['platform'] != 'linux/' + machine:
                    raise ValueError('Dependency artifact targets a different thread image or platform')
                repository = item['repository']
                full_name = repository if isinstance(repository, str) else repository.get('fullName', repository.get('full_name', ''))
                if full_name.rsplit('/', 1)[-1] != runtime['repository_name']:
                    raise ValueError('Dependency artifact targets another repository')
                kept = previous.get(build_id)
                if kept and kept.get('fingerprint') == request['fingerprint']:
                    results.append({**kept, 'kept': True})
                    continue
                directory = boot / build_id
                if directory.is_symlink() or not directory.resolve().is_relative_to(boot.resolve()):
                    raise ValueError('Dependency staging directory escapes the owner boot')
                artifacts = {artifact['name']: artifact for artifact in item['artifacts']}
                if set(artifacts) != {'manifest.json', 'dependencies.tar.gz'}:
                    raise ValueError('Dependency receipt must name the manifest and archive')
                for name, artifact in artifacts.items():
                    path = directory / name
                    if path.is_symlink() or not path.is_file() or path.stat().st_size != artifact['size']:
                        raise ValueError('Dependency artifact size differs from its build receipt')
                    if artifact['size'] > MAX_ARCHIVE_BYTES or digest_file(path, time.monotonic() + max(0, deadline - time.time())) != artifact['sha256']:
                        raise ValueError('Dependency artifact differs from its build receipt')
                manifest = read_json(directory / 'manifest.json')
                if manifest['fingerprint'] != request['fingerprint']:
                    raise ValueError('Dependency manifest differs from the requested build')
                result = restore(sandbox / 'repos' / runtime['repository_name'], runtime, manifest,
                                 directory / 'dependencies.tar.gz', sandbox, min(30, deadline - time.time()))
                results.append({'build_id': build_id, **result})
            except (ValueError, KeyError, TypeError, AttributeError, OSError, tarfile.TarError) as error:
                results.append({'build_id': build_id, 'status': 'installing_normally', 'reason': str(error)})
        result = {'status': 'reused' if any(item['status'] == 'reused' for item in results) else 'installing_normally',
                  'preparations': results}
    except (ValueError, KeyError, TypeError, AttributeError, OSError) as error:
        result = {'status': 'installing_normally', 'reason': str(error), 'preparations': results}
    status_file.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    temporary = status_file.with_suffix('.tmp')
    temporary.write_bytes(canonical(result) + b'\n')
    os.replace(temporary, status_file)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest='command', required=True)
    for name in ('discover', 'prepare', 'restore'):
        command = commands.add_parser(name)
        command.add_argument('--repository', required=True)
        command.add_argument('--runtime', required=True)
        if name == 'prepare':
            command.add_argument('--selection', required=True)
            command.add_argument('--output', required=True)
            command.add_argument('--source-inputs')
            command.add_argument('--git-dependencies')
        if name == 'restore':
            command.add_argument('--manifest', required=True)
            command.add_argument('--archive', required=True)
            command.add_argument('--sandbox', default='/sandbox')
            command.add_argument('--timeout', type=float, default=30)
    commands.add_parser('status')
    boot_command = commands.add_parser('restore-boot')
    boot_command.add_argument('--boot', required=True)
    boot_command.add_argument('--sandbox', default='/sandbox')
    args = parser.parse_args()
    if args.command == 'status':
        path = Path('/sandbox/.system-minion/dependency-preparation.json')
        result = {'status': 'installing_normally', 'preparations': []}
        try:
            if path.is_file() and not path.is_symlink() and path.stat().st_size <= 1024 * 1024:
                value = read_json(path)
                if isinstance(value, dict) and value.get('status') in ('reused', 'installing_normally'):
                    result = value
        except (ValueError, OSError):
            pass
        print(json.dumps(result, sort_keys=True))
        return 0
    if args.command == 'restore-boot':
        def boot_expired(signum, frame):
            raise TimeoutError('Dependency startup allowance has expired')
        signal.signal(signal.SIGALRM, boot_expired)
        signal.setitimer(signal.ITIMER_REAL, 30)
        try:
            print(json.dumps(restore_boot(args.boot, args.sandbox), sort_keys=True))
        finally:
            signal.setitimer(signal.ITIMER_REAL, 0)
        return 0
    try:
        runtime = read_json(args.runtime)
        if args.command == 'discover':
            result = discover(args.repository, runtime)
        elif args.command == 'prepare':
            result = prepare(args.repository, runtime, read_json(args.selection), args.output, args.source_inputs,
                             read_json(args.git_dependencies) if args.git_dependencies else None)
        else:
            # Also bound discovery and compressed stream reads, which precede loop checks.
            def expired(signum, frame):
                raise TimeoutError('Dependency restoration exceeded its startup allowance')
            signal.signal(signal.SIGALRM, expired)
            signal.setitimer(signal.ITIMER_REAL, min(max(args.timeout, 0.001), 30))
            result = restore(args.repository, runtime, read_json(args.manifest), args.archive, args.sandbox, args.timeout)
        print(json.dumps(result, sort_keys=True))
    except (ValueError, OSError, subprocess.SubprocessError, tarfile.TarError) as error:
        print(json.dumps({'status': 'installing_normally', 'reason': str(error)}))
        return 1
    finally:
        if args.command == 'restore':
            signal.setitimer(signal.ITIMER_REAL, 0)
    return 0


if __name__ == '__main__':
    sys.exit(main())
