#!/usr/bin/env python3
"""Assemble a complete native Mac catalog from retained payloads and a signed baseline."""
import argparse
import copy
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile

ORIGIN = 'https://dl.tryhamster.dev/'


def module(scripts, name):
    spec = importlib.util.spec_from_file_location(name.replace('-', '_'), scripts / (name + '.py'))
    value = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(value)
    return value


def download(pin, destination):
    if not pin['uri'].startswith(ORIGIN + 'releases/') or not 0 < pin['bytes'] <= 2 * 1024**3:
        raise ValueError('Native baseline must use a bounded public release object')
    subprocess.run(['curl', '--fail', '--silent', '--show-error', '--proto', '=https',
                    '--connect-timeout', '10', '--max-time', '300', '--max-filesize', str(pin['bytes']),
                    '--output', str(destination), pin['uri']], check=True)
    if destination.stat().st_size != pin['bytes'] or file_sha(destination) != pin['sha256']:
        raise ValueError('Native object differs from its frozen digest')


def file_sha(path):
    digest = hashlib.sha256()
    with path.open('rb') as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b''):
            digest.update(block)
    return digest.hexdigest()


def collector_ready(native_signals, plan, payloads, assembly_inputs):
    """Whether this catalog's Signals carries the collector and its System CLI stops it with telemetry."""
    def member(name, path):
        if name in plan['components']:
            file = payloads / name / path
            return file.read_bytes() if file.is_file() else None
        with tarfile.open(Path(assembly_inputs[name]['archive'])) as bundle:
            for item in bundle.getmembers():
                if item.isfile() and item.name.removeprefix('./') == path:
                    return bundle.extractfile(item).read()
        return None
    signals = [member('signals', path) for path in (native_signals.COLLECTOR, native_signals.COLLECTOR_CONFIG)]
    helper = member('system-helper', 'bin/system')
    return all(item is not None for item in signals) and helper is not None and native_signals.helper_stops_collector(helper)


def assemble(scripts, inputs, sources, selection, output):
    sys.path.insert(0, str(scripts))
    import native_signals
    managed = module(scripts, 'managed-component')
    native = module(scripts, 'native-local-darwin')
    portable = module(scripts, 'portable-native-release')
    preparation = module(scripts, 'dependency-preparation-package')
    require = native.require
    require(set(selection) == {'baseline', 'release_id', 'version'} and not output.exists(), 'Exact native catalog selection and new output required')
    package = inputs / 'components'
    plan = native.load(package / 'artifacts/assembly-inputs.json')['plan']
    require(plan['platform'] == native.PLATFORM, 'This recipe requires the native Mac component payloads')
    with tempfile.TemporaryDirectory(prefix='.native-catalog-', dir=output.parent) as temp:
        root = Path(temp).resolve();payloads = root / 'components';payloads.mkdir()
        managed.unpack(package / 'artifacts/native-components.tar.gz', payloads)
        envelope = root / 'baseline.json'
        download(selection['baseline'], envelope)
        baseline = portable.verified_darwin_baseline(envelope, scripts.parent / 'distribution/native/release-public-key.pem')
        reference = root / 'catalog.json'
        download(portable.relocated_pin(baseline['catalog'], ORIGIN.rstrip('/')), reference)
        catalog = native.load(reference)
        portable.validate_catalog(catalog)
        require(set(plan['components']) <= set(catalog['profile']['artifacts']), 'Retained component is outside the complete catalog')
        # Bind the downloaded complete catalog to its signed artifact identities.
        for name, artifact in catalog['profile']['artifacts'].items():
            old = baseline['artifacts'][name]
            require((artifact['sha256'], artifact['bytes'], artifact['sourceCommit']) ==
                    (old['sha256'], old['bytes'], old['source_commit']), 'Catalog differs from the signed baseline')
        tracks = native.load(scripts.parent / 'distribution/tracks.json')
        candidate = copy.deepcopy(tracks['tracks']['general-release'])
        candidate['release_id'] = selection['release_id']
        tracks['tracks']['developer-preview'] = candidate
        repositories, assembly_inputs = {}, {}
        for name, artifact in catalog['profile']['artifacts'].items():
            if name not in plan['components']:
                archive = root / artifact['archive']
                download(portable.relocated_pin(baseline['artifacts'][name], ORIGIN.rstrip('/')), archive)
                assembly_inputs[name] = {'archive': str(archive)}
                continue
            expected = plan['components'][name]['sourceCommit']
            receipt = native.load(payloads / (name + '.provenance.json'))
            if name == 'openshell':
                for acquisition in receipt['inputs']:
                    if acquisition.get('role') in ('cli', 'gateway'):
                        filename = 'openshell-' + acquisition['role'] + '.source.tar.gz'
                        require(acquisition['path'] == filename, 'Unexpected retained OpenShell archive')
                        acquisition['path'] = str(payloads / filename)
                (payloads / (name + '.provenance.json')).write_text(json.dumps(receipt, sort_keys=True) + '\n')
            binding = candidate['components'][name]
            binding['source_commit'] = expected
            binding['version'] = expected
            binding.setdefault('artifacts', {}).pop(native.TARGET, None)
            if name == 'zitadel':
                binding['version'] = native.load(payloads / name / 'identity-build.json')['version']
            source_name = 'source' if name in {'agent', 'studio', 'system-helper'} else name
            if source_name not in repositories:
                checkout = root / (source_name + '-source')
                subprocess.run(['git', 'clone', '--quiet', str(sources / (source_name + '.bundle')), str(checkout)], check=True)
                repositories[source_name] = checkout
            repository = repositories[source_name]
            if name == 'agent':
                subprocess.run(['git', '-C', str(repository), 'checkout', '--quiet', '--detach', expected], check=True)
            assembly_inputs[name] = {'payload': str(payloads / name), 'receipt': str(payloads / (name + '.provenance.json')), 'repository': str(repository)}
        # Frozen cross-platform worker input is independent of the Mac host binary.
        prepared_studio = (payloads / 'studio' / 'studio/lib/dependency-preparation/installation.json').is_file()
        if 'studio' in plan['components'] and not prepared_studio and not (inputs / 'preparation-worker').is_dir():
            raise ValueError('Candidate Studio requires its pinned preparation-worker artifact input')
        if (inputs / 'preparation-worker').is_dir() and not prepared_studio:
            require('studio' in plan['components'] and 'releases' in plan['components'],
                    'Preparation assembly requires candidate Studio and Releases components')
            payload = payloads / 'studio'
            receipt_path = payloads / 'studio.provenance.json'
            receipt = native.load(receipt_path)
            require(receipt['files'] == native.files(payload), 'Studio payload changed before preparation assembly')
            subprocess.run(['git', '-C', str(repositories['source']), 'checkout', '--quiet', '--detach', plan['systemCommit']], check=True)
            receipt['inputs'].extend(preparation.stage(scripts, inputs, sources, repositories['source'],
                payload / 'studio/lib/dependency-preparation', 'linux/arm64',
                plan['components']['releases']['sourceCommit'], managed))
            receipt['files'] = native.files(payload)
            receipt_path.write_text(json.dumps(receipt, sort_keys=True) + '\n')
            preparation.configure_catalog(catalog)
        elif prepared_studio:
            preparation.configure_catalog(catalog)
        native_signals.configure_catalog(catalog, collector_ready(native_signals, plan, payloads, assembly_inputs))
        application = catalog['applications']['manifest']
        application.update(version=selection['version'], sourceCommit=plan['systemCommit'], sourceTree=subprocess.check_output(['git', '-C', str(repositories['source']), 'rev-parse', plan['systemCommit'] + '^{tree}'], text=True).strip())
        native.assemble(tracks, 'developer-preview', catalog, native.load(reference), assembly_inputs, output)
        for filename in ('system-helper.source.tar.gz', 'system-helper.cli-evidence.json'):
            if (payloads / filename).exists():shutil.copyfile(payloads / filename, output / filename)
        (output / 'managed-assembly.json').write_text(json.dumps({'schemaVersion':1, 'baseline':selection['baseline'], 'plan':plan, 'component_receipt_sha256':file_sha(package/'receipt.json'), 'runtime_qualified':False},sort_keys=True)+'\n')
    return output


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('--tools-dir',type=Path,default=Path(__file__).resolve().parent)
    p.add_argument('--artifact-inputs',type=Path,default=os.environ.get('RELEASE_ARTIFACT_INPUTS'))
    p.add_argument('--source-inputs',type=Path,default=os.environ.get('RELEASE_SOURCE_INPUTS'))
    p.add_argument('--selection',default=os.environ.get('CATALOG_SPEC'))
    p.add_argument('--output',type=Path,required=True)
    a=p.parse_args();assemble(a.tools_dir.resolve(),a.artifact_inputs.resolve(),a.source_inputs.resolve(),json.loads(a.selection),a.output.resolve())


if __name__=='__main__':main()
