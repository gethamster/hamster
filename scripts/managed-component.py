#!/usr/bin/env python3
"""Import retained managed-build artifacts into the native System assembler.

The operator pins a controller receipt's SHA256 in the assembly inputs. This
command verifies that receipt, its accepted source and required checks, then
copies or extracts the measured output for Linux AMD64, Linux ARM64, or macOS
ARM64. It verifies native executable headers and never invokes a compiler.
"""
import argparse
import importlib.util
import json
from pathlib import Path, PurePosixPath
import re
import shutil
import struct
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


def import_component(plan, name, receipt_path, receipt_sha256, artifact_directory, artifact_name, output):
    regular(receipt_path, 8 * 1024**2)
    producer.require(re.fullmatch('[a-f0-9]{64}', receipt_sha256) is not None
                     and producer.sha(receipt_path) == receipt_sha256, 'Controller receipt SHA256 differs')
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
    producer.require(configuration['required_checks'] and len(checks) == len(configuration['required_checks'])
                     and {row['name'] for row in checks} == set(configuration['required_checks'])
                     and all(row['passed'] is True and re.fullmatch('[a-f0-9]{64}', row['evidence_sha256']) for row in checks),
                     'Managed build lacks required check evidence')
    rows = result['outcome']['artifacts']
    producer.require(len({row['name'] for row in rows}) == len(rows), 'Duplicate managed artifact')
    artifacts = {row['name']: row for row in rows}
    inputs = [{'path': str(receipt_path.resolve()), 'sha256': receipt_sha256, 'bytes': receipt_path.stat().st_size,
               'sourceCommit': source['commit_sha'], 'sourceTree': source['tree_sha'], 'buildId': build['id']}]

    def measured(selected):
        producer.require(selected in artifacts and PurePosixPath(selected).name == selected
                         and selected not in ('.', '..'), 'Unknown managed artifact')
        path = artifact_directory / selected
        regular(path, MAX_ARTIFACT)
        row = artifacts[selected]
        producer.require(path.stat().st_size == row['size'] and producer.sha(path) == row['sha256'],
                         'Retained artifact differs from controller receipt')
        inputs.append({'path': str(path.resolve()), 'sha256': row['sha256'], 'bytes': row['size']})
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
        else:
            producer.require(name == 'releases' and artifact_name == 'releases', 'Expected a native component archive')
            (root / 'bin').mkdir()
            shutil.copyfile(artifact, root / 'bin/releases')
            (root / 'bin/releases').chmod(0o755)
            shutil.copyfile(measured('LICENSE'), root / 'LICENSE')
        producer.require((root / 'LICENSE').is_file(), 'Component license is missing')
        provenance = Path(temporary) / 'provenance.json'
        record_payload(plan, name, root, provenance, inputs)
        if name == 'system-helper':
            inventory = producer.inventory(root)
            producer.require(set(inventory) == {'bin/system', 'LICENSE'},
                             'CLI assembly requires exactly the helper and its license')
            row = artifacts[artifact_name]
            cli = {'sourceCommit': source['commit_sha'], 'sourceTree': source['tree_sha'],
                   'managedReceiptSha256': receipt_sha256,
                   'artifacts': {'system-helper': {
                       'sourceCommit': source['commit_sha'], 'platform': plan['platform'],
                       'archive': str(artifact.resolve()), 'sha256': row['sha256'], 'bytes': row['size'],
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
    args = parser.parse_args()
    import_component(producer.load(args.plan), args.component, Path(args.receipt), args.receipt_sha256,
                     Path(args.artifacts), args.artifact_name, Path(args.output))


if __name__ == '__main__':
    main()
