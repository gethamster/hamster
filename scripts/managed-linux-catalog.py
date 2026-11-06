#!/usr/bin/env python3
"""Assemble the Linux native catalog from retained builds and a signed baseline."""
import argparse
import copy
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

sys.dont_write_bytecode = True
from importlib.util import module_from_spec, spec_from_file_location


def module(scripts, name):
    spec = spec_from_file_location(name.replace('-', '_'), scripts / (name + '.py'))
    value = module_from_spec(spec)
    spec.loader.exec_module(value)
    return value


def assemble(scripts, inputs, sources, selection, output):
    sys.path.insert(0, str(scripts))
    shared = module(scripts, 'managed-native-catalog')
    managed = module(scripts, 'managed-component')
    native = module(scripts, 'native-host-amd64')
    builder = module(scripts, 'native-host-amd64-build')
    preparation = module(scripts, 'dependency-preparation-package')
    portable = module(scripts, 'portable-native-release')
    native.require(set(selection) == {'baseline', 'release_id', 'version'} and not output.exists(),
                   'Exact Linux catalog selection and new output required')
    package = inputs / 'components'
    plan = native.load(package / 'artifacts/assembly-inputs.json')['plan']
    native.require(plan['platform'] == native.PLATFORM, 'Linux AMD64 component payloads required')
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='.linux-catalog-', dir=output.parent) as temp:
        root = Path(temp).resolve()
        components = root / 'components'
        components.mkdir()
        managed.unpack(package / 'artifacts/native-components.tar.gz', components)
        envelope = root / 'baseline.json'
        shared.download(selection['baseline'], envelope)
        sre = root / 'sre'
        subprocess.run(['git', 'clone', '--quiet', str(sources / 'sre.bundle'), str(sre)], check=True)
        sre_identity = native.load(sources / 'sre.json')
        subprocess.run(['git', '-C', str(sre), 'checkout', '--quiet', '--detach', sre_identity['commit_sha']], check=True)
        native.require(subprocess.check_output(['git', '-C', str(sre), 'rev-parse', 'HEAD^{tree}'], text=True).strip() == sre_identity['tree_sha'],
                       'SRE validator tree differs from frozen source input')
        sys.path.insert(0, str(sre / 'scripts'))
        baseline, _ = portable.verified_native_baseline(
            envelope, scripts.parent / 'distribution/native/release-public-key.pem', sre / 'scripts')
        reference = root / 'catalog.json'
        shared.download(portable.relocated_pin(baseline['catalog'], shared.ORIGIN.rstrip('/')), reference)
        catalog = native.load(reference)
        portable.validate_catalog(catalog, 'linux-x86_64')
        artifacts = catalog['profile']['artifacts']
        native.require(set(plan['components']) <= set(artifacts), 'Retained component is outside the complete catalog')
        complete = copy.deepcopy(plan)
        for name, artifact in artifacts.items():
            old = baseline['artifacts'][name]
            native.require((artifact['sha256'], artifact['bytes'], artifact['sourceCommit']) ==
                           (old['sha256'], old['bytes'], old['source_commit']), 'Catalog differs from signed baseline')
            if name not in plan['components']:
                archive = root / artifact['archive']
                shared.download(portable.relocated_pin(old, shared.ORIGIN.rstrip('/')), archive)
                payload = components / name
                payload.mkdir()
                managed.unpack(archive, payload)
                complete['components'][name] = {'sourceCommit': old['source_commit']}
                native.record_payload(complete, name, payload, components / (name + '.provenance.json'), [
                    {'path': str(archive), 'sha256': old['sha256'], 'bytes': old['bytes']},
                    {'path': str(envelope), 'sha256': native.sha(envelope), 'bytes': envelope.stat().st_size}])
                continue
            payload = components / name
            receipt = native.load(components / (name + '.provenance.json'))
            native.require(receipt['files'] == native.inventory(payload)
                           and receipt['sourceCommit'] == plan['components'][name]['sourceCommit'],
                           'Retained component changed after verified import')
            # Resolve shared libraries from this pinned Linux assembly environment.
            # Executable bytes and the owning build receipt remain unchanged.
            builder.bundle_libraries(payload)
            receipt['files'] = native.inventory(payload)
            receipt['executables'] = native.platform_files(payload)
            receipt['assemblyLibraries'] = {key: value for key, value in receipt['files'].items()
                                            if key.startswith('lib/')}
            (components / (name + '.provenance.json')).unlink()
            native.put(components / (name + '.provenance.json'), receipt)
        prepared_studio = (components / 'studio' / 'studio/lib/dependency-preparation/installation.json').is_file()
        if 'studio' in plan['components'] and not prepared_studio and not (inputs / 'preparation-worker').is_dir():
            raise ValueError('Candidate Studio requires its pinned preparation-worker artifact input')
        if (inputs / 'preparation-worker').is_dir() and not prepared_studio:
            native.require('studio' in plan['components'] and 'releases' in plan['components'],
                           'Preparation assembly requires candidate Studio and Releases components')
            system_source = root / 'preparation-system-source'
            subprocess.run(['git', 'clone', '--quiet', str(sources / 'source.bundle'), str(system_source)], check=True)
            subprocess.run(['git', '-C', str(system_source), 'checkout', '--quiet', '--detach', plan['systemCommit']], check=True)
            payload = components / 'studio'
            receipt_path = components / 'studio.provenance.json'
            receipt = native.load(receipt_path)
            receipt['inputs'].extend(preparation.stage(scripts, inputs, sources, system_source,
                payload / 'studio/lib/dependency-preparation', 'linux/amd64',
                plan['components']['releases']['sourceCommit'], managed))
            receipt['files'] = native.inventory(payload)
            receipt['executables'] = native.platform_files(payload)
            receipt_path.unlink()
            native.put(receipt_path, receipt)
            preparation.configure_catalog(catalog)
        elif prepared_studio:
            preparation.configure_catalog(catalog)
        native.assemble(catalog, complete, components, output, selection['version'])
        for filename in ('system-helper.source.tar.gz', 'system-helper.cli-evidence.json'):
            if (components / filename).exists():
                shutil.copyfile(components / filename, output / filename)
        native.put(output / 'managed-assembly.json', {
            'schemaVersion': 1, 'releaseId': selection['release_id'], 'baseline': selection['baseline'],
            'plan': complete, 'componentReceiptSha256': native.sha(package / 'receipt.json'),
            'runtimeQualified': False})
    return output


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--artifact-inputs', type=Path, default=os.environ.get('RELEASE_ARTIFACT_INPUTS'))
    parser.add_argument('--source-inputs', type=Path, default=os.environ.get('RELEASE_SOURCE_INPUTS'))
    parser.add_argument('--selection', default=os.environ.get('CATALOG_SPEC'))
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    assemble(Path(__file__).resolve().parent, args.artifact_inputs.resolve(), args.source_inputs.resolve(),
             json.loads(args.selection), args.output.resolve())


if __name__ == '__main__':
    main()
