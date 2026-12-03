#!/usr/bin/env python3
"""Retain the installation's preparation implementation and Linux worker inputs."""
import hashlib
import io
import importlib.util
import json
from pathlib import Path
import shutil
import subprocess
import tarfile

ENGINE = 'registry.dagger.io/engine@sha256:2a7c054e0864e297671c24a0726ebf1c9747d70291b8843b1726daaff200a334'


def sha(path):
    value = hashlib.sha256()
    with path.open('rb') as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b''):
            value.update(block)
    return value.hexdigest()


def implementation_files(root):
    files = ['preparation.py', 'dagger.json', 'pyproject.toml']
    if (root / 'uv.lock').is_file(): files.append('uv.lock')
    files.extend(p.relative_to(root).as_posix() for p in (root / 'src').rglob('*.py'))
    return files


def archive(root, destination, files):
    with tarfile.open(destination, 'w', format=tarfile.USTAR_FORMAT) as out:
        for relative in sorted(files):
            path = root / relative
            if path.is_symlink() or not path.is_file():
                raise ValueError('Preparation packages contain regular files only')
            data = path.read_bytes()
            info = tarfile.TarInfo(relative)
            info.size, info.mode, info.mtime = len(data), 0o644, 0
            out.addfile(info, io.BytesIO(data))


def stage(scripts, inputs, sources, system_source, destination, platform, releases_commit, module):
    """The existing retained artifact verifier binds worker checks/source/bytes."""
    if destination.exists():
        raise ValueError('Preparation resource output already exists')
    pins = json.loads((system_source / 'distribution/dependency-preparation/sources.json').read_text())
    if releases_commit != pins['releases']['commit']:
        raise ValueError('Linux worker revision differs from the installation source manifest')
    dependency = inputs / 'preparation-worker'
    receipt_path = dependency / 'receipt.json'
    receipt = json.loads(receipt_path.read_bytes())
    # artifact_inputs is already a verified input of the outer managed build.
    # Still validate its complete success receipt and exact selected revision.
    worker = destination.parent / '.preparation-worker'
    plan = {'platform': {'os': 'linux', 'architecture': 'x86_64' if platform == 'linux/amd64' else 'arm64'},
            'components': {'releases': {'sourceCommit': releases_commit}}}
    module.import_component(plan, 'releases', receipt_path, sha(receipt_path),
                            dependency / 'artifacts', 'releases', worker)
    destination.mkdir(parents=True)
    archive(worker, destination / 'worker.tar', ['bin/releases'])
    provenance = json.loads(worker.with_suffix('.provenance.json').read_bytes())
    worker_sha = sha(worker / 'bin/releases')
    shutil.rmtree(worker)
    worker.with_suffix('.provenance.json').unlink()
    checkout = destination.parent / '.preparation-sre'
    identity = json.loads((sources / 'sre.json').read_bytes())
    if identity['commit_sha'] != pins['sre']['commit']:
        raise ValueError('Controller revision differs from the installation source manifest')
    subprocess.run(['git', 'clone', '--quiet', str(sources / 'sre.bundle'), str(checkout)], check=True)
    subprocess.run(['git', '-C', str(checkout), 'checkout', '--quiet', '--detach', identity['commit_sha']], check=True)
    actual = subprocess.check_output(['git', '-C', str(checkout), 'rev-parse', 'HEAD^{tree}'], text=True).strip()
    if actual != identity['tree_sha']:
        raise ValueError('Controller source tree differs from frozen source input')
    controller = destination / 'controller'
    controller.mkdir()
    for path in sorted((checkout / 'managed-releases').glob('*.py')):
        if not path.name.startswith('test_'):
            shutil.copyfile(path, controller / path.name)
    implementation = system_source / 'packages/dependency-preparation'
    files = implementation_files(implementation)
    archive(implementation, destination / 'module.tar', files)
    shutil.copyfile(implementation / 'preparation.py', destination / 'preparation.py')
    shutil.copyfile(system_source / 'scripts/local-dependency-preparation.py', destination / 'launch.py')
    (destination / 'launch.py').chmod(0o755)
    python_spec = importlib.util.spec_from_file_location('preparation_python', system_source / 'scripts/preparation-python.py')
    python = importlib.util.module_from_spec(python_spec)
    python_spec.loader.exec_module(python)
    host = 'darwin/arm64' if platform == 'linux/arm64' else 'linux/amd64'
    python_pin = pins['python'][host]
    python.download(python_pin, destination / 'python.tar.gz')
    shutil.copyfile(system_source / 'scripts/preparation-python.py', destination / 'preparation_python.py')

    (destination / 'installation.json').write_text(json.dumps({
        'schema_version': 1, 'controller': 'controller/local_service.py',
        'python': {**python_pin, 'archive': 'python.tar.gz'},
        'runtime': {'platform': platform, 'engine_image': ENGINE,
                    'worker_archive': 'worker.tar', 'worker_archive_sha256': sha(destination / 'worker.tar'),
                    'worker_sha256': worker_sha, 'preparation_module': 'module.tar',
                    'preparation_sha256': sha(destination / 'module.tar')},
        'source_inputs': {'sre': identity, 'releases': receipt['build']['source']},
    }, sort_keys=True) + '\n')
    shutil.rmtree(checkout)
    return provenance['inputs'] + [{'path': str(destination / 'python.tar.gz'), 'sha256': python_pin['sha256'], 'bytes': python_pin['bytes'], 'uri': python_pin['uri']}, {'sourceCommit': identity['commit_sha'], 'sourceTree': identity['tree_sha'],
                                    'sha256': sha(sources / 'sre.bundle'), 'bytes': (sources / 'sre.bundle').stat().st_size, 'path': str(sources / 'sre.bundle')}]


def stage_inputs(system_source, inputs, sources, destination, platform):
    """Shared by owning native component builders and retained catalog assembly."""
    if inputs is None or sources is None:
        raise ValueError('Studio preparation requires verified artifact and source input directories')
    scripts = system_source / 'scripts'
    spec = importlib.util.spec_from_file_location('preparation_managed_component', scripts / 'managed-component.py')
    managed = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(managed)
    pins = json.loads((system_source / 'distribution/dependency-preparation/sources.json').read_text())
    return stage(scripts, Path(inputs), Path(sources), system_source, destination, platform,
                 pins['releases']['commit'], managed)


PORT = 17424


def free_port(services):
    """17424 unless another service holds it (the Mac sandbox owner does), else the next free port."""
    used = {port for name, service in services.items() if name != 'dependency-preparation'
            for port in (service.get('ports') or {}).values()}
    current = ((services.get('dependency-preparation') or {}).get('ports') or {}).get('http')
    for port in ([current] if current else []) + list(range(PORT, PORT + 100)):
        if port not in used:
            return port
    raise ValueError('no free local port for dependency preparation')


def configure_catalog(catalog):
    """Use the installed Studio resources; keep all component and project identities."""
    profile = catalog['profile']
    if 'sandbox-images' not in profile['artifacts']:
        return
    services = profile['services']
    executable = 'studio/lib/dependency-preparation/launch.py'
    port = free_port(services)
    environment = {'PATH': '/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin'}
    services['dependency-preparation'] = {
        'artifact': 'studio', 'role': 'service', 'executable': executable,
        'arguments': ['serve', '--state', '{state}'], 'environment': environment,
        'inheritEnvironment': ['HOME'], 'ports': {'http': port},
        'stateDirectories': ['config/dependency-preparation'],
    }
    services['studio']['environment']['SYSTEM_DEPENDENCY_PREPARATION_CONFIG_FILE'] = '{state}/config/dependency-preparation/studio-env.json'
    initialise = [v for v in catalog.get('initialise', []) if v.get('executable') != executable]
    for item in initialise:
        if item.get('arguments', [])[:2] == ['sandbox', 'prepare']:
            item['unlessExists'] = 'config/sandbox/refresh-on-start'
    # Sandbox preparation is already an earlier initializer. Refresh the runtime
    # binding each startup so upgraded base images cannot select stale caches.
    initialise.append({'artifact': 'studio', 'service': 'dependency-preparation', 'executable': executable,
        'arguments': ['initialize', '--state', '{state}', '--releases', '{artifact:releases}/bin/releases',
                      '--images', '{artifact:sandbox-images}', '--studio-url', 'http://127.0.0.1:{port:studio/http}',
                      '--port', '{port:dependency-preparation/http}'], 'environment': environment, 'unlessExists': 'config/dependency-preparation/refresh-on-start'})
    catalog['initialise'] = initialise
    order = [name for name in catalog['order'] if name != 'dependency-preparation']
    position = order.index('studio')
    catalog['order'] = order[:position] + ['dependency-preparation'] + order[position:]
    catalog['readiness']['dependency-preparation'] = {'tcpPort': 'http'}
