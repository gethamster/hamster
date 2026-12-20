#!/usr/bin/env python3
"""Import retained managed-build artifacts into the native System assembler.

The operator pins a controller receipt's digest in the assembly inputs. This
command verifies that receipt, its accepted source and required checks, then
copies or extracts the measured output for Linux AMD64, Linux ARM64, or macOS
ARM64. It verifies native executable headers and never invokes a compiler.
"""
import argparse
import hashlib
import importlib.util
import json
from pathlib import Path, PurePosixPath
import re
import shutil
import stat
import struct
import subprocess
import tarfile
import tempfile

spec = importlib.util.spec_from_file_location('native_producer', Path(__file__).with_name('native-host-amd64.py'))
producer = importlib.util.module_from_spec(spec)
spec.loader.exec_module(producer)
MAX_ARTIFACT = 2 * 1024**3
MAX_EXPANDED = 4 * 1024**3
PLATFORMS = {
    ('linux', 'x86_64'): 'linux/amd64',
    ('linux', 'arm64'): 'linux/arm64',
    ('darwin', 'arm64'): 'darwin/arm64',
}


def clear_inherited_setgid(root):
    """Drop the setgid bit directories inherit from a setgid staging parent.

    A payload staged on a host whose working directory is setgid (a shared
    group-owned spool) gets setgid on every directory it creates. The bit is
    an accident of where staging ran, not part of the component, so it is
    removed; privileged bits on files are still rejected by the payload check.
    """
    for path in [root, *root.rglob('*')]:
        mode = path.lstat().st_mode
        if stat.S_ISDIR(mode) and mode & stat.S_ISGID:
            path.chmod(stat.S_IMODE(mode) & ~stat.S_ISGID)


def record_payload(plan, name, root, receipt_path, inputs):
    if plan['platform'] == producer.PLATFORM:
        return producer.record_payload(plan, name, root, receipt_path, inputs)
    platform = plan['platform']
    binaries = []
    for path in producer.files(root):
        with path.open('rb') as stream:
            header = stream.read(20)
        if header[:4] == b'\x7fELF':
            producer.require(platform == {'os': 'linux', 'architecture': 'arm64'}
                             and len(header) == 20 and header[4:6] == b'\x02\x01'
                             and struct.unpack('<H', header[18:20])[0] == 183,
                             'Component contains a foreign ELF executable')
            binaries.append(path.relative_to(root).as_posix())
        elif header[:4] == b'\xcf\xfa\xed\xfe':
            producer.require(platform == {'os': 'darwin', 'architecture': 'arm64'}
                             and len(header) >= 8 and struct.unpack('<I', header[4:8])[0] == 0x100000C,
                             'Component contains a foreign Mach-O executable')
            binaries.append(path.relative_to(root).as_posix())
        else:
            producer.require(header[:4] not in (b'\xfe\xed\xfa\xcf', b'\xca\xfe\xba\xbe', b'\xbe\xba\xfe\xca')
                             and header[:2] != b'MZ', 'Component contains a foreign executable')
    producer.require(binaries, 'Component contains no measured native executable')
    receipt = {'schemaVersion': 1, 'artifact': name, 'platform': platform,
               'sourceCommit': plan['components'][name]['sourceCommit'],
               'inputs': [{key: value for key, value in row.items() if key != 'path'} for row in inputs],
               'files': producer.inventory(root), 'executables': binaries}
    producer.put(receipt_path, receipt)
    return receipt


def regular(path, limit):
    producer.require(path.is_file() and not path.is_symlink() and 0 < path.stat().st_size <= limit,
                     'Expected a bounded regular artifact')


def unpack(archive, root):
    seen, total = set(), 0
    with tarfile.open(archive) as source:
        for member in source:
            relative = PurePosixPath(member.name)
            producer.require(member.name and not relative.is_absolute() and '..' not in relative.parts
                             and '\\' not in member.name and not any(ord(c) < 32 for c in member.name)
                             and relative.as_posix() not in seen, 'Invalid component archive path')
            seen.add(relative.as_posix())
            total += member.size
            producer.require((member.isfile() or member.isdir()) and not member.mode & 0o7000
                             and 0 <= member.size and total <= MAX_EXPANDED and len(seen) <= 100000,
                             'Invalid or oversized component archive')
            target = root.joinpath(*relative.parts)
            if member.isdir():
                target.mkdir(parents=True, exist_ok=True)
            else:
                target.parent.mkdir(parents=True, exist_ok=True)
                with source.extractfile(member) as incoming, target.open('xb') as outgoing:
                    shutil.copyfileobj(incoming, outgoing, 1024**2)
                producer.require(target.stat().st_size == member.size, 'Incomplete component archive')
                target.chmod(0o755 if member.mode & 0o111 else 0o644)
    # Folders made under a setgid staging parent inherit setgid; later inventories (OpenShell's
    # normalization reads one before the payload is finished) refuse privileged bits.
    clear_inherited_setgid(root)


def normalize_adam(root, platform):
    # Preserve the owning release archive, including its dependency licenses.
    # Adam packages one versioned root rather than the assembler's bin layout.
    triples = {'linux/amd64': 'x86_64-unknown-linux-gnu',
               'linux/arm64': 'aarch64-unknown-linux-gnu',
               'darwin/arm64': 'aarch64-apple-darwin'}
    entries = list(root.iterdir())
    producer.require(len(entries) == 1 and entries[0].is_dir()
                     and re.fullmatch(r'adam-v[0-9]+\.[0-9]+\.[0-9]+(?:[-+][A-Za-z0-9.-]+)?-'
                                      + re.escape(triples[platform]), entries[0].name),
                     'Expected the owning Adam release directory')
    package = entries[0]
    producer.require((package / 'adam').is_file() and (package / 'LICENSE').is_file(),
                     'Adam release lacks its executable or license')
    for path in package.iterdir():
        path.rename(root / path.name)
    package.rmdir()
    (root / 'bin').mkdir()
    (root / 'adam').rename(root / 'bin/adam')


# The gateway starts these compute drivers as separate programs found next to it
# (OpenShell 0.1.11-system.1 and later), so a build that publishes them ships them
# beside the gateway. Podman runs Standalone's standard gateway.
OPENSHELL_DRIVERS = {
    'linux/amd64': ('openshell-driver-docker', 'openshell-driver-podman'),
    'linux/arm64': ('openshell-driver-docker', 'openshell-driver-podman'),
    'darwin/arm64': ('openshell-driver-docker',),
}


def openshell_archive(cli_name, executable, platform):
    """The archive of `executable` from the same release and target as the CLI archive."""
    name = cli_name.replace('openshell-', executable + '-', 1)
    if platform in {'linux/amd64', 'linux/arm64'}:
        name = name.replace('-unknown-linux-musl', '-unknown-linux-gnu')
    return name


def normalize_openshell(root, gateway, drivers=()):
    """Combine the CLI payload with the gateway and its compute driver archives."""
    expected = {'bin/openshell', 'LICENSE', 'LICENSE-UPSTREAM'}
    producer.require(set(producer.inventory(root)) == expected, 'Unexpected OpenShell CLI contents')
    for executable, archive in [('openshell-gateway', gateway), *drivers]:
        with tempfile.TemporaryDirectory(prefix='.' + executable + '-', dir=root.parent) as temporary:
            incoming = Path(temporary)
            unpack(archive, incoming)
            expected = {'bin/' + executable, 'LICENSE', 'LICENSE-UPSTREAM'}
            producer.require(set(producer.inventory(incoming)) == expected, 'Unexpected ' + executable + ' contents')
            for license_name in ('LICENSE', 'LICENSE-UPSTREAM'):
                producer.require((root / license_name).read_bytes() == (incoming / license_name).read_bytes(),
                                 'OpenShell CLI and ' + executable + ' licenses differ')
            shutil.copy2(incoming / ('bin/' + executable), root / ('bin/' + executable))



def agent_payload(plan, root, source, inputs):
    producer.require(source is not None and source.resolve() == source and source.is_dir(),
                     'Agent assembly requires the accepted System source')
    def git(*args):
        return subprocess.check_output(['git', '-C', str(source), *args], text=True).strip()
    commit = plan['components']['agent']['sourceCommit']
    producer.require(git('rev-parse', 'HEAD') == commit
                     and not git('status', '--porcelain', '--untracked-files=all'),
                     'Agent verifier must come from the accepted clean System source')
    triples = {'linux/amd64': ('Linux', 'x86_64', 'x86_64-unknown-linux-gnu'),
               'linux/arm64': ('Linux', 'aarch64', 'aarch64-unknown-linux-gnu'),
               'darwin/arm64': ('Darwin', 'arm64', 'aarch64-apple-darwin')}
    platform = PLATFORMS[(plan['platform']['os'], plan['platform']['architecture'])]
    os_name, architecture, target = triples[platform]
    entries = list(root.iterdir())
    producer.require(len(entries) == 1 and entries[0].is_dir()
                     and re.fullmatch(r'system-agent-[0-9]+\.[0-9]+\.[0-9]+-' + re.escape(target), entries[0].name),
                     'Expected the owning Agent package directory')
    verifier = source / 'apps/agent/scripts/native_package.py'
    specification = importlib.util.spec_from_file_location('trusted_native_package', verifier)
    owner = importlib.util.module_from_spec(specification)
    # Loading the verifier must not create generated files in the accepted tree.
    import sys
    before = sys.dont_write_bytecode
    try:
        sys.dont_write_bytecode = True
        specification.loader.exec_module(owner)
    finally:
        sys.dont_write_bytecode = before
    manifest = owner.verify(entries[0])
    producer.require(manifest['source']['gitCommit'] == commit and manifest['source']['dirty'] is False
                     and manifest['source']['files'] == owner.source_files(source / 'apps/agent')
                     and manifest['platform'] == {'os': os_name, 'architecture': architecture, 'rustTarget': target},
                     'Agent package source or platform differs from its retained build')
    expected = plan['components']['agent'].get('execution')
    producer.require(expected is None or manifest['build']['execution'] == expected,
                     'Agent execution differs from the frozen assembly plan')
    shutil.copyfile(entries[0] / 'app/LICENSE', root / 'LICENSE')
    inputs.append({'path': str(verifier), 'sha256': producer.sha(verifier), 'bytes': verifier.stat().st_size,
                   'sourceCommit': commit, 'sourceTree': git('rev-parse', 'HEAD^{tree}')})


def identity_runtime(plan, root, metadata, archive, source, version, inputs, *, source_identity=None):
    producer.require(metadata.get('schema_version') == 1 and metadata.get('component') == 'zitadel'
                     and metadata.get('loopbackOnly') is True
                     and metadata.get('platform') == PLATFORMS[(plan['platform']['os'], plan['platform']['architecture'])]
                     and metadata.get('archive') == archive.name
                     and metadata.get('sha256') == producer.sha(archive)
                     and metadata.get('bytes') == archive.stat().st_size,
                     'Identity archive does not match its owning build metadata')
    build_version = metadata.get('version')
    if build_version is not None:
        producer.require(version in (None, build_version) and source_identity is not None
                         and metadata.get('sourceCommit') == plan['components']['zitadel']['sourceCommit']
                         and metadata.get('sourceTree') == source_identity['tree_sha']
                         and metadata.get('sharedPort') is True
                         and all(re.fullmatch('[a-f0-9]{64}', metadata.get(key, ''))
                                 for key in ('listenerPatchSha256', 'sharedPortPatchSha256')),
                         'Identity native metadata differs from the verified build source')
        version = build_version
    producer.require(source is not None and source.resolve() == source and source.is_dir()
                     and isinstance(version, str) and re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?', version),
                     'Identity assembly requires the accepted System source and explicit version')
    def git(*args):
        return subprocess.check_output(['git', '-C', str(source), *args], text=True).strip()
    producer.require(git('rev-parse', 'HEAD') == plan['systemCommit']
                     and not git('status', '--porcelain', '--untracked-files=all'),
                     'Identity runtime helpers must come from the accepted clean System source')
    tree = git('rev-parse', 'HEAD^{tree}')
    producer.require(set(producer.inventory(root)) == {'bin/zitadel', 'LICENSE'},
                     'Identity archive must contain only its binary and license')
    for name in ('run.py', 'authorization.py'):
        helper = source / 'apps/studio/deploy/identity' / name
        regular(helper, 1024**2)
        shutil.copyfile(helper, root / 'bin' / name)
        inputs.append({'path': str(helper), 'sha256': producer.sha(helper), 'bytes': helper.stat().st_size,
                       'sourceCommit': plan['systemCommit'], 'sourceTree': tree})
    # The launcher serves the build it ships with: run.py reads this pin beside it.
    producer.put(root / 'bin/identity-pin.json', {'version': version,
                                                  'revision': plan['components']['zitadel']['sourceCommit']})
    producer.require((root / 'bin/identity-pin.json').is_file(), 'Identity runtime must carry the pin its launcher reads')
    producer.put(root / 'identity-build.json', {
        'version': version, 'upstreamCommit': plan['components']['zitadel']['sourceCommit'],
        'loopbackOnly': True, 'platform': {'os': plan['platform']['os'],
            'architecture': 'amd64' if plan['platform']['architecture'] == 'x86_64' else plan['platform']['architecture']},
        'binarySha256': producer.sha(root / 'bin/zitadel'),
        **({key: metadata[key] for key in ('sourceTree', 'sharedPort', 'listenerPatchSha256', 'sharedPortPatchSha256')}
           if build_version is not None else {})})


def import_component(plan, name, receipt_path, receipt_sha256, artifact_directory, artifact_name, output,
                     *, system_source=None, identity_version=None, runtime_images=None):
    producer.require(runtime_images is None or name == 'openshell', 'Runtime image bundle belongs only to OpenShell')
    regular(receipt_path, 8 * 1024**2)
    registered = len(receipt_sha256) == 96
    receipt_digest = receipt_sha256
    algorithm = 'sha384' if registered else 'sha256'
    width = 96 if registered else 64

    def digest(path):
        if not registered:
            return producer.sha(path)
        with path.open('rb') as data:
            return hashlib.file_digest(data, 'sha384').hexdigest()

    producer.require(re.fullmatch('[a-f0-9]{%d}' % width, receipt_sha256) is not None
                     and digest(receipt_path) == receipt_sha256, f'Controller receipt {algorithm.upper()} differs')
    receipt = json.loads(receipt_path.read_bytes())
    build, result = receipt['build'], receipt['result']
    source, configuration = build['source'], build['configuration']
    platform = PLATFORMS.get((plan['platform'].get('os'), plan['platform'].get('architecture')))
    producer.require(platform is not None and name in plan['components']
                     and build['schema_version'] == 1 and build['state'] == 'succeeded'
                     and configuration['platform'] == platform
                     and source['commit_sha'] == plan['components'][name]['sourceCommit']
                     and producer.COMMIT.fullmatch(source['tree_sha'])
                     and result['outcome']['status'] == 'succeeded', 'Managed build does not match assembly inputs')
    checks = result['outcome']['checks']
    producer.require(len(checks) == len(configuration['required_checks'])
                     and {row['name'] for row in checks} == set(configuration['required_checks'])
                     and all(row['passed'] is True and re.fullmatch('[a-f0-9]{%d}' % width, row.get('evidence_' + algorithm, '')) for row in checks),
                     'Managed build lacks required check evidence')
    rows = result['outcome']['artifacts']
    producer.require(len({row['name'] for row in rows}) == len(rows), 'Duplicate managed artifact')
    artifacts = {row['name']: row for row in rows}
    # Preserve the installer catalog fields after verification. They are never
    # used to authenticate a registered runner's receipt or artifact.
    catalog_receipt = producer.sha(receipt_path) if registered else receipt_digest
    inputs = [{'path': str(receipt_path.resolve()), 'sha256': catalog_receipt,
               **({'sha384': receipt_digest} if registered else {}), 'bytes': receipt_path.stat().st_size,
               'sourceCommit': source['commit_sha'], 'sourceTree': source['tree_sha'], 'buildId': build['id']}]

    def measured(selected):
        producer.require(selected in artifacts and PurePosixPath(selected).name == selected
                         and selected not in ('.', '..'), 'Unknown managed artifact')
        path = artifact_directory / selected
        regular(path, MAX_ARTIFACT)
        row = artifacts[selected]
        producer.require(path.stat().st_size == row['size'] and digest(path) == row.get(algorithm),
                         'Retained artifact differs from controller receipt')
        inputs.append({'path': str(path.resolve()), 'sha256': producer.sha(path) if registered else row['sha256'],
                       **({'sha384': row['sha384']} if registered else {}), 'bytes': row['size']})
        return path

    producer.require(not output.exists() and not output.with_suffix('.provenance.json').exists()
                     and not output.with_suffix('.cli-evidence.json').exists(),
                     'Assembly input already exists')
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='.managed-component-', dir=output.parent) as temporary:
        root = Path(temporary) / 'payload'
        root.mkdir()
        artifact = measured(artifact_name)
        if artifact_name.endswith('.tar.gz'):
            unpack(artifact, root)
            if name == "adam":
                normalize_adam(root, platform)
            elif name == 'openshell':
                producer.require(artifact_name.startswith('openshell-')
                                 and not artifact_name.startswith('openshell-gateway-'),
                                 'Select the OpenShell CLI archive')
                inputs[-1].update(role='cli', asset=artifact_name)
                gateway_name = openshell_archive(artifact_name, 'openshell-gateway', platform)
                gateway = measured(gateway_name)
                inputs[-1].update(role='gateway', asset=gateway_name)
                drivers = []
                for executable in OPENSHELL_DRIVERS[platform]:
                    driver_name = openshell_archive(artifact_name, executable, platform)
                    if driver_name not in artifacts:
                        # Releases before 0.1.11 run these drivers inside the gateway.
                        continue
                    drivers.append((executable, measured(driver_name)))
                    inputs[-1].update(role=executable.removeprefix('openshell-'), asset=driver_name)
                normalize_openshell(root, gateway, drivers)
                if runtime_images is not None:
                    runtime_spec = importlib.util.spec_from_file_location('managed_local_runtime_images', Path(__file__).with_name('native-runtime-images.py'))
                    runtime = importlib.util.module_from_spec(runtime_spec)
                    runtime_spec.loader.exec_module(runtime)
                    inputs.append(runtime.attach(root, runtime_images, platform))
        else:
            producer.require(name == 'releases' and artifact_name == 'releases', 'Expected a native component archive')
            (root / 'bin').mkdir()
            shutil.copyfile(artifact, root / 'bin/releases')
            (root / 'bin/releases').chmod(0o755)
            shutil.copyfile(measured('LICENSE'), root / 'LICENSE')
        if name == 'agent':
            agent_payload(plan, root, system_source, inputs)
        producer.require((root / 'LICENSE').is_file(), 'Component license is missing')
        if name == 'zitadel':
            metadata = json.loads(measured('component.json').read_bytes())
            identity_runtime(plan, root, metadata, artifact, system_source, identity_version, inputs, source_identity=source)
        provenance = Path(temporary) / 'provenance.json'
        clear_inherited_setgid(root)
        record_payload(plan, name, root, provenance, inputs)
        if name == 'system-helper':
            inventory = producer.inventory(root)
            producer.require(set(inventory) == {'bin/system', 'LICENSE'},
                             'CLI assembly requires exactly the helper and its license')
            row = artifacts[artifact_name]
            cli = {'sourceCommit': source['commit_sha'], 'sourceTree': source['tree_sha'],
                   'managedReceiptSha256': catalog_receipt,
                   **({'managedReceiptSha384': receipt_digest} if registered else {}),
                   'artifacts': {'system-helper': {
                       'sourceCommit': source['commit_sha'], 'platform': platform,
                       'archive': str(artifact.resolve()), 'sha256': producer.sha(artifact) if registered else row['sha256'],
                       **({'sha384': row['sha384']} if registered else {}), 'bytes': row['size'],
                       'members': {key: {field: value[field] for field in ('sha256', 'bytes')}
                                   for key, value in inventory.items()}}}}
        root.rename(output)
        provenance.rename(output.with_suffix('.provenance.json'))
        if name == 'system-helper':
            producer.put(output.with_suffix('.cli-evidence.json'), cli)
    return output


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('plan', 'component', 'receipt', 'receipt-sha256', 'artifacts', 'artifact-name', 'output'):
        parser.add_argument('--' + name, required=True)
    parser.add_argument('--system-source', type=Path, help='Accepted clean System checkout for Agent verification or identity runtime helpers')
    parser.add_argument('--identity-version', help='Selected identity component version; does not rebuild the binary')
    parser.add_argument('--runtime-images', type=Path, help='Verified retained local runtime bundle for OpenShell')
    args = parser.parse_args()
    import_component(producer.load(args.plan), args.component, Path(args.receipt), args.receipt_sha256,
                     Path(args.artifacts), args.artifact_name, Path(args.output),
                     system_source=args.system_source, identity_version=args.identity_version, runtime_images=args.runtime_images)


if __name__ == '__main__':
    main()
