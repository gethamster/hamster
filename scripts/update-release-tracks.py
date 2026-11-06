#!/usr/bin/env python3
"""Turn a signed component publication into a bounded manifest proposal.

This command neither signs nor publishes. The existing release authority signs
the event; repository checks qualify the resulting combination before merge.
"""
import argparse
import copy
import hashlib
import importlib
import importlib.util
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile
from urllib.parse import urlsplit
import track_catalog
import urllib.request

STANDALONE_PUBLIC_KEY = Path(__file__).resolve().parents[1] / 'distribution/native/standalone-release-public-key.pem'


PUBLIC_ORIGIN = 'https://dl.tryhamster.dev'


def fetch_public(uri, path, expected=None):
    key = uri.removeprefix(PUBLIC_ORIGIN + '/')
    if (not uri.startswith(PUBLIC_ORIGIN + '/') or not key.startswith(('releases/', 'components/'))
            or not re.fullmatch(r'[A-Za-z0-9_./-]+', key)
            or any(part in ('', '.', '..') for part in key.split('/'))):
        raise ValueError('metadata must name an immutable public release object')
    class NoRedirect(urllib.request.HTTPRedirectHandler):
        def redirect_request(self, *args, **kwargs):
            return None
    with urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect()).open(urllib.request.Request(uri, headers={"User-Agent": "hamster-releases/1"}), timeout=60) as response:
        data = response.read(2 * 1024**2 + 1)
    if not 0 < len(data) <= 2 * 1024**2:
        raise ValueError('public release metadata exceeds its limit')
    if expected and (len(data) != expected['bytes'] or hashlib.sha256(data).hexdigest() != expected['sha256']):
        raise ValueError('public release metadata differs from its pin')
    path.write_bytes(data)
    return path


def fetch_event(uri, destination):
    import operator_config
    project = operator_config.project()
    bucket = operator_config.bucket('SYSTEM_ARTIFACT_BUCKET')
    url = urlsplit(uri)
    if uri.startswith(PUBLIC_ORIGIN + '/'):
        if not re.fullmatch(re.escape(PUBLIC_ORIGIN) + r'/releases/component-events/[0-9a-f]{64}\.json', uri):
            raise ValueError('event must name an immutable component publication object')
        path = fetch_public(uri, destination / url.path.rsplit('/', 1)[-1])
        if hashlib.sha256(path.read_bytes()).hexdigest() != path.stem:
            raise ValueError('component event differs from its immutable object identity')
        return path
    if url.scheme == 'gs':
        if not re.fullmatch(re.escape('gs://' + bucket) + r'/releases/component-events/[0-9a-f]{64}\.json', uri):
            raise ValueError('event must name an immutable component publication object')
        metadata = json.loads(subprocess.check_output([
            'gcloud', 'storage', 'objects', 'describe', uri, '--project', project,
            '--format=json(size,generation)',
        ]))
        size, generation = int(metadata['size']), str(metadata['generation'])
        if not 0 < size <= 2 * 1024**2 or not generation.isdigit() or int(generation) <= 0:
            raise ValueError('invalid component event storage identity or size')
        path = destination / url.path.rsplit('/', 1)[-1]
        subprocess.run(['gcloud', 'storage', 'cp', uri + '#' + generation, str(path),
                        '--project', project], check=True)
        data = path.read_bytes()
        if len(data) != size or hashlib.sha256(data).hexdigest() != path.stem:
            raise ValueError('component event differs from its immutable object identity')
        return path
    parts = url.path.split('/')
    if (url.scheme != 'https' or url.netloc != 'github.com' or url.query or url.fragment
            or len(parts) != 7 or parts[1] != 'gethamster'
            or parts[3:5] != ['releases', 'download']):
        raise ValueError('event must be an immutable gethamster GitHub release asset')
    repo, tag, asset = parts[2], parts[5], parts[6]
    if any(not value or any(c not in 'abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789._-' for c in value) for value in (repo, tag, asset)):
        raise ValueError('invalid event release identity')
    metadata = json.loads(subprocess.check_output(['gh', 'api', f'repos/gethamster/{repo}/releases/tags/{tag}']))
    entries = [entry for entry in metadata['assets'] if entry['name'] == asset]
    if metadata['draft'] or len(entries) != 1 or not 0 < entries[0]['size'] <= 2 * 1024**2:
        raise ValueError('event asset is missing, draft, or too large')
    subprocess.run(['gh', 'release', 'download', tag, '--repo', f'gethamster/{repo}', '--pattern', asset, '--dir', str(destination)], check=True)
    return destination / asset


def propose_point(manifest, event, contracts):
    fields = {'schema_version', 'component', 'target', 'expected_point_sha256',
              'expected_manifest_sha256', 'revision', 'artifact', 'descriptor'}
    if set(event) != fields:
        raise ValueError('invalid component point event fields')
    name, target = event['component'], event['target']
    preview = manifest['tracks']['developer-preview']
    component = preview['components'].get(name)
    descriptor = preview['targets'].get(target)
    if not component or not descriptor or target not in component['artifacts'] or name not in descriptor['components']:
        raise ValueError('component point is not enrolled in the target')
    revision = component.get('target_revisions', {}).get(target, component)
    prior = dict(version=revision['version'], source_commit=revision['source_commit'])
    if (prior == event['revision'] and component['artifacts'][target] == event['artifact']
            and descriptor == event['descriptor']):
        return copy.deepcopy(manifest)
    if (contracts.digest({'revision': prior, 'artifact': component['artifacts'][target]})
            != event['expected_point_sha256']
            or descriptor['manifest']['sha256'] != event['expected_manifest_sha256']):
        raise ValueError('component point or target descriptor changed; regenerate the event')
    if event['descriptor']['components'] != descriptor['components']:
        raise ValueError('component point cannot change target membership')
    if track_catalog.is_standalone_target(target) and target != 'standalone-linux-x86_64':
        raise ValueError('configured instance target is read-only')
    result = copy.deepcopy(manifest)
    next_preview = result['tracks']['developer-preview']
    selected = next_preview['components'][name]
    selected['artifacts'][target] = event['artifact']
    selected.setdefault('target_revisions', {})[target] = event['revision']
    next_preview['targets'][target] = event['descriptor']
    next_preview['generation'] = max(entry['generation'] for entry in manifest['tracks'].values()) + 1
    next_preview['release_id'] = 'system-' + contracts.digest(next_preview)[:24]
    contracts.validate(result)
    return result


def propose(manifest, event, contracts):
    contracts.validate(manifest)
    if type(event.get('schema_version')) is int and event['schema_version'] == 2:
        return propose_point(manifest, event, contracts)
    if set(event) != {'schema_version', 'component', 'expected_component_sha256', 'release', 'targets'} or type(event['schema_version']) is not int or event['schema_version'] != 1:
        raise ValueError('unsupported component publication event')
    name = event['component']
    current = manifest['tracks']['developer-preview']
    if name not in current['components']:
        raise ValueError('component is not enrolled in the System manifest')
    prior = current['components'][name]
    replacement = event['release']
    if replacement == prior:
        return copy.deepcopy(manifest)
    if contracts.digest(prior) != event['expected_component_sha256']:
        raise ValueError('component publication is stale; regenerate against the current pin')
    if replacement['version'] == prior['version']:
        raise ValueError('published component versions are immutable')
    if set(event['targets']) != set(replacement['artifacts']):
        raise ValueError('publication must include every affected target manifest')
    result = copy.deepcopy(manifest)
    preview = result['tracks']['developer-preview']
    preview['components'][name] = replacement
    for target, descriptor in event['targets'].items():
        if target != 'standalone-linux-x86_64' and track_catalog.is_standalone_target(target):
            raise ValueError('The configured instance target is read-only; qualify a new standalone target before publishing components')
        if target not in preview['targets'] or name not in descriptor['components']:
            raise ValueError('publication cannot enroll a new deployment target')
        if set(descriptor['components']) != set(preview['targets'][target]['components']):
            raise ValueError('single-component publication cannot change target membership')
        if descriptor['manifest'] == preview['targets'][target]['manifest']:
            raise ValueError('changed components require a newly generated target manifest')
        preview['targets'][target] = descriptor
    preview['generation'] = max(entry['generation'] for entry in manifest['tracks'].values()) + 1
    preview['release_id'] = 'system-' + contracts.digest(preview)[:24]
    contracts.validate(result)
    return result


def verify_target(data, manifest, target, contracts, releases, key):
    selected = manifest['tracks']['developer-preview']
    pin = selected['targets'][target]['manifest']
    if len(data) != pin['bytes'] or hashlib.sha256(data).hexdigest() != pin['sha256']:
        raise ValueError('target metadata differs from the proposed immutable pin')
    if track_catalog.is_standalone_target(target):
        # This native adapter has its own existing signing authority and schema.
        # Do not infer trust or interpret native components as OCI images.
        path = Path(releases.__file__).resolve().parents[1] / 'standalone/runtime.py'
        spec = importlib.util.spec_from_file_location('standalone_target_runtime', path)
        runtime = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(runtime)
        def validate(value):
            if type(value.get('schema_version')) is not int or value['schema_version'] != 3:
                raise ValueError('Standalone target requires the current schema 3 native manifest')
            canonical = target == 'standalone-linux-x86_64'
            if canonical != (value.get('kind') == 'standalone-native-openshell-vertex'):
                raise ValueError('Native target identity differs from its signed deployment kind')
            # These are already-published immutable artifacts, including retained
            # manifests from before optional runtime extensions were introduced.
            return runtime.validate_installed_manifest(value)
        value = releases.verify(data, STANDALONE_PUBLIC_KEY, validator=validate)
        contracts.validate_native(selected, target, value)
        return
    value = json.loads(data, object_pairs_hook=contracts.unique)
    if value.get('schemaVersion') == 2:
        path = Path(__file__).with_name('package-docker-track.py')
        spec = importlib.util.spec_from_file_location('docker_track_metadata', path)
        docker = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(docker)
        docker.validate_metadata(value, selected, target)
        return
    if 'payload' in value:
        value = releases.verify(data, key, validator=lambda entry: entry)
    if 'artifacts' in value:
        contracts.validate_native(selected, target, value)
        return
    for name in selected['targets'][target]['components']:
        component = selected['components'][name]
        revision = component.get('target_revisions', {}).get(target, component)
        artifact = component['artifacts'][target]
        image = artifact['uri'].removeprefix('oci://')
        if 'components' in value:
            actual = value['components'].get(name, {})
            matched = (actual.get('image') == image and actual.get('version') == revision['version']
                       and actual.get('source_commit') == revision['source_commit'])
        else:
            matched = any(entry.get('image') == image and
                          (entry.get('sourceCommit') == revision['source_commit'] or entry.get('source_revision') == revision['source_commit'])
                          for entry in value.get('images', {}).values())
        if not matched:
            raise ValueError('target metadata omits or changes a selected component')


def verify_targets(manifest, event, contracts, releases, key, directory, *, metadata_store=None):
    import operator_config
    project = operator_config.project()
    bucket = operator_config.bucket('SYSTEM_ARTIFACT_BUCKET')
    for target in event['targets']:
        artifact = manifest['tracks']['developer-preview']['targets'][target]['manifest']
        target_directory = directory / target
        target_directory.mkdir()
        path = target_directory / 'target.json'
        if artifact['uri'].startswith(PUBLIC_ORIGIN + '/'):
            fetch_public(artifact['uri'], path, artifact)
        elif artifact['uri'].startswith('gs://'):
            if not artifact['uri'].startswith('gs://' + bucket + '/releases/'):
                raise ValueError('target metadata is outside the configured immutable artifact bucket')
            metadata = json.loads(subprocess.check_output(['gcloud', 'storage', 'objects', 'describe', artifact['uri'], '--project', project, '--format=json(size,generation)']))
            if int(metadata['size']) != artifact['bytes'] or not 0 < artifact['bytes'] <= 2 * 1024**2 or not str(metadata['generation']).isdigit():
                raise ValueError('target metadata storage identity or size differs')
            subprocess.run(['gcloud', 'storage', 'cp', artifact['uri'] + '#' + str(metadata['generation']), str(path), '--project', project], check=True)
        else:
            fetched = fetch_event(artifact['uri'], target_directory)
            path = fetched
        if path.stat().st_size > 2 * 1024**2:
            raise ValueError('target metadata exceeds verification limit')
        verify_target(path.read_bytes(), manifest, target, contracts, releases, key)
        if (metadata_store is not None
                and artifact['uri'].startswith('https://github.com/gethamster/oss-system/releases/download/')
                and artifact['uri'].endswith('.json')):
            metadata_store.immutable(path, 'gs://' + bucket + '/releases/metadata/' + artifact['sha256'] + '.json')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--manifest', type=Path, default=Path('distribution/tracks.json'))
    event = parser.add_mutually_exclusive_group(required=True)
    event.add_argument('--event', type=Path)
    event.add_argument('--event-uri')
    parser.add_argument('--public-key', type=Path, default=Path('distribution/native/release-public-key.pem'))
    parser.add_argument('--tools-dir', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    sys.path.insert(0, str(args.tools_dir.resolve()))
    contracts = importlib.import_module('track_rollout').tracks
    releases = importlib.import_module('native_release')
    with tempfile.TemporaryDirectory(prefix='system-release-event-') as temporary:
        path = args.event or fetch_event(args.event_uri, Path(temporary))
        data = path.read_bytes()
        releases.verify(data, args.public_key, validator=lambda value: value)
        event = json.loads(releases.decode(data)[1], object_pairs_hook=contracts.unique)
        manifest = contracts.parse(json.dumps(track_catalog.load(args.manifest)).encode())
        output = propose(manifest, event, contracts)
    args.output.write_text(json.dumps(track_catalog.template(output), indent=2, ensure_ascii=False) + '\n')
    print(json.dumps({'changed': output != manifest, 'manifest_digest': contracts.digest(output['tracks']['developer-preview'])}))


if __name__ == '__main__':
    main()
