#!/usr/bin/env python3
"""Prepare native assembly payloads from frozen managed-build inputs, without compiling."""
import argparse
import importlib.util
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location('managed_component', Path(__file__).with_name('managed-component.py'))
managed = importlib.util.module_from_spec(spec)
spec.loader.exec_module(managed)
producer = managed.producer


def prepare(inputs, source_inputs, identity, selection, output):
    # With no explicit commit, the retained receipt is the component identity.
    # Frozen selections keep their explicit revisions and validation below.
    selection = json.loads(json.dumps(selection))
    if 'system_commit' not in selection:
        producer.require(identity is not None, 'Owning System source required')
        selection['system_commit'] = identity['commit_sha']
    for row in selection.get('components', {}).values():
        if isinstance(row, dict) and 'source_commit' not in row:
            producer.require(isinstance(row.get('input'), str) and producer.NAME.fullmatch(row['input']), 'Invalid component input name')
            receipt = producer.load(inputs / row['input'] / 'receipt.json')
            row['source_commit'] = receipt['build']['source']['commit_sha']
    producer.require(set(selection) == {'platform', 'system_commit', 'components'}
                     and selection['platform'] in managed.PLATFORMS.values()
                     and re.fullmatch('[a-f0-9]{40}', selection['system_commit'])
                     and isinstance(selection['components'], dict) and selection['components'],
                     'Exact native assembly selection required')
    platform = next({'os': os_name, 'architecture': architecture}
                    for (os_name, architecture), value in managed.PLATFORMS.items()
                    if value == selection['platform'])
    plan = {'schemaVersion': 1, 'platform': platform, 'systemCommit': selection['system_commit'], 'components': {}}
    for name, row in selection['components'].items():
        producer.require(producer.NAME.fullmatch(name) and isinstance(row, dict)
                         and {'input', 'artifact', 'source_commit'} <= set(row)
                         and not set(row) - {'input', 'artifact', 'source_commit', 'identity_version'}
                         and producer.NAME.fullmatch(row['input'])
                         and re.fullmatch('[a-f0-9]{40}', row['source_commit']), 'Invalid component selection')
        plan['components'][name] = {'sourceCommit': row['source_commit']}
    producer.require(not output.exists(), 'Assembly output already exists; reconcile before retrying')
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='.managed-assembly-', dir=output.parent) as temporary:
        root = Path(temporary).resolve()
        source = None
        if {'agent', 'zitadel'} & set(plan['components']):
            producer.require(identity is not None and source_inputs is not None, 'Owning System source required')
            source = root / 'source'
            subprocess.run(['git', 'clone', '--quiet', str(source_inputs / 'source.bundle'), str(source)], check=True)
            for expression, expected in [('HEAD', identity['commit_sha']), ('HEAD^{tree}', identity['tree_sha'])]:
                actual = subprocess.check_output(['git', '-C', str(source), 'rev-parse', expression], text=True).strip()
                producer.require(actual == expected, 'Owning System source identity differs')
            # New assembly tooling can consume earlier frozen application builds.
            subprocess.run(['git', '-C', str(source), 'merge-base', '--is-ancestor',
                            plan['systemCommit'], identity['commit_sha']], check=True)
            subprocess.run(['git', '-C', str(source), 'checkout', '--quiet', '--detach', plan['systemCommit']], check=True)
        components = root / 'components'
        components.mkdir()
        for name, row in selection['components'].items():
            incoming = inputs / row['input']
            receipt = incoming / 'receipt.json'
            if name == 'agent':
                subprocess.run(['git', '-C', str(source), 'merge-base', '--is-ancestor',
                                row['source_commit'], plan['systemCommit']], check=True)
                subprocess.run(['git', '-C', str(source), 'checkout', '--quiet', '--detach',
                                row['source_commit']], check=True)
            elif name == 'zitadel':
                subprocess.run(['git', '-C', str(source), 'checkout', '--quiet', '--detach',
                                plan['systemCommit']], check=True)
            managed.import_component(plan, name, receipt, producer.sha(receipt), incoming / 'artifacts',
                                     row['artifact'], components / name, system_source=source,
                                     identity_version=row.get('identity_version'))
            if name == 'openshell':
                provenance = components / 'openshell.provenance.json'
                retained = producer.load(provenance)
                retained['version'] = row['source_commit']
                for acquisition in retained['inputs']:
                    if acquisition.get('role') in ('cli', 'gateway'):
                        filename = 'openshell-' + acquisition['role'] + '.source.tar.gz'
                        shutil.copyfile(incoming / 'artifacts' / acquisition['asset'], components / filename)
                        acquisition['path'] = filename
                provenance.write_text(json.dumps(retained, sort_keys=True) + '\n')
            if name == 'system-helper':
                # Keep CLI evidence relocatable when this archive is unpacked by a later job.
                original = components / 'system-helper.source.tar.gz'
                shutil.copyfile(incoming / 'artifacts' / row['artifact'], original)
                evidence = components / 'system-helper.cli-evidence.json'
                cli = producer.load(evidence)
                cli['artifacts']['system-helper']['archive'] = original.name
                evidence.write_text(json.dumps(cli, sort_keys=True) + '\n')
        # One deterministic archive keeps payloads and provenance together for the next assembly step.
        staged = root / 'output'
        staged.mkdir()
        producer.archive_payload(components, staged / 'native-components.tar.gz')
        producer.put(staged / 'assembly-inputs.json', {
            'schemaVersion': 1, 'plan': plan, 'components': {
                name: producer.load(components / (name + '.provenance.json'))
                for name in plan['components']}})
        staged.rename(output)
    return output


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--artifact-inputs', type=Path, default=os.environ.get('RELEASE_ARTIFACT_INPUTS'))
    parser.add_argument('--source-inputs', type=Path, default=os.environ.get('RELEASE_SOURCE_INPUTS'))
    parser.add_argument('--identity', default=os.environ.get('RELEASE_SOURCE_IDENTITY'))
    parser.add_argument('--selection', default=os.environ.get('ASSEMBLY_SPEC'))
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    producer.require(args.artifact_inputs is not None and args.selection is not None, 'Frozen artifact inputs required')
    prepare(args.artifact_inputs.resolve(), args.source_inputs.resolve() if args.source_inputs else None,
            json.loads(args.identity) if args.identity else None, json.loads(args.selection), args.output.resolve())


if __name__ == '__main__':
    main()
