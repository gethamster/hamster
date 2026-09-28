#!/usr/bin/env python3
"""Promote one accepted Foundry component into Local without building."""
from __future__ import annotations
import argparse
import copy
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import tempfile
import urllib.error
import urllib.parse
import urllib.request

SPEC = importlib.util.spec_from_file_location('local_stack', Path(__file__).with_name('local_stack.py'))
local_stack = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(local_stack)
COMPONENTS = ('discover', 'discover-runs', 'deliver', 'deliver-bridge', 'release', 'signals')
SHA = re.compile(r'(?:[0-9a-f]{40}|[0-9a-f]{64})\Z')
DIGEST = re.compile(r'sha256:[0-9a-f]{64}\Z')
KEY = re.compile(r'[a-zA-Z0-9_-]{8,128}\Z')
MAX_METADATA = 4 * 1024**2
MAX_BLOB = 1024**3
MANIFEST_TYPES = ', '.join(('application/vnd.oci.image.manifest.v1+json', 'application/vnd.docker.distribution.manifest.v2+json'))


def require(condition, message):
    if not condition:
        raise ValueError(message)


def manifest_hash(lock):
    return hashlib.sha256(json.dumps(lock, sort_keys=True, separators=(',', ':')).encode()).hexdigest()


def image_parts(image):
    require(isinstance(image, str) and bool(local_stack.IMAGE.fullmatch(image)), 'image must be pinned by digest')
    name, digest = image.rsplit('@', 1)
    registry, repository = name.split('/', 1)
    require(all(part not in ('', '.', '..') for part in repository.split('/')), 'invalid image repository')
    return registry, repository, digest


def validate_association(component, release, build):
    require(component in COMPONENTS, 'component is not allowlisted for system promotion')
    require(build.get('component') == component, 'artifact receipt belongs to a different component')
    require(release.get('schema_version') == 1 and release.get('state') == 'succeeded', 'Foundry release is not verified')
    require(release.get('tenant_id') == 'foundry' and release.get('project_id') == local_stack.project_map('foundry')['system'], 'release is outside Foundry system scope')
    for key in ('idempotency_key', 'thread_id', 'brief_id', 'run_id', 'branch_ref', 'validation_id', 'preview_id', 'actor_id'):
        require(isinstance(release.get(key), str) and bool(release[key]), 'release identity is incomplete')
    for key in ('commit_sha', 'validated_tree_sha', 'expected_main_head', 'merge_commit_sha'):
        require(isinstance(release.get(key), str) and bool(SHA.fullmatch(release[key])), 'release source association is incomplete')
    require(release['merge_commit_sha'] != release['commit_sha'], 'release must record the new merge commit')
    require(build.get('schema_version') == 1 and build.get('platform') == 'linux/arm64', 'unsupported build receipt')
    require(build.get('built_commit') == release['commit_sha'] and build.get('tree_sha') == release['validated_tree_sha'], 'build source does not match the accepted tree')
    source_registry, source_name, digest = image_parts(build.get('image'))
    require(source_registry in ('localhost:17350', '127.0.0.1:17350'), 'artifact must come from the scoped Foundry registry')
    _, reviewed_name, reviewed_digest = image_parts(release.get('artifact_digest'))
    require(source_name == reviewed_name and digest == reviewed_digest and build.get('artifact_digest') == digest, 'build artifact differs from the reviewed digest')
    require(bool(re.fullmatch(r'[0-9a-f]{64}', build.get('recipe_hash', ''))), 'build recipe provenance missing')
    return {'built_commit': release['commit_sha'], 'validated_tree_sha': release['validated_tree_sha'],
            'expected_main_head': release['expected_main_head'], 'merge_commit_sha': release['merge_commit_sha'],
            'artifact_digest': digest, 'build_id': build.get('build_id'), 'recipe_hash': build['recipe_hash'],
            'component': build['component'], 'source_image': build['image'], 'reviewed_image': release['artifact_digest'],
            **{key: release[key] for key in ('tenant_id', 'project_id', 'thread_id', 'brief_id', 'branch_ref', 'validation_id', 'preview_id', 'actor_id')},
            'release_id': release['idempotency_key'], 'run_id': release['run_id']}


def candidate_lock(current, component, image):
    local_stack.validate_lock(current)
    require(component in COMPONENTS, 'component is not allowlisted')
    image_parts(image)
    candidate = copy.deepcopy(current)
    candidate['images'][component] = image
    local_stack.validate_lock(candidate)
    require(all(candidate['images'][name] == value for name, value in current['images'].items() if name != component), 'unrelated component changed')
    return candidate


def atomic_private(path, value):
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    fd, name = tempfile.mkstemp(prefix='.' + path.name + '-', dir=path.parent)
    try:
        with os.fdopen(fd, 'w') as output:
            json.dump(value, output, indent=2); output.write('\n'); output.flush(); os.fsync(output.fileno())
        os.replace(name, path)
    finally:
        if os.path.exists(name): os.unlink(name)


def fetch_release(foundry_state, release_key):
    require(bool(KEY.fullmatch(release_key)), 'invalid release key')
    credentials = json.loads((foundry_state / 'credentials.json').read_text())
    require(credentials.get('scope') == 'foundry', 'Foundry state scope mismatch')
    url = f'http://127.0.0.1:17303/v1/releases/{release_key}?tenant_id=foundry&project_id={local_stack.project_map("foundry")["system"]}'
    request = urllib.request.Request(url, headers={'Authorization': 'Bearer ' + credentials['release']})
    opener = urllib.request.build_opener(NoRedirect)
    with opener.open(request, timeout=15) as response:
        return json.loads(read_metadata(response))


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def read_metadata(response):
    data = response.read(MAX_METADATA + 1)
    require(len(data) <= MAX_METADATA, 'registry metadata exceeds limit')
    return data


def registry_request(url, method='GET', data=None, headers=None):
    # Every URL derives from fixed loopback registry origins; never follow redirects.
    return urllib.request.build_opener(NoRedirect).open(urllib.request.Request(url, method=method, data=data, headers=headers or {}), timeout=30)


def copy_artifact(build):
    source, repository, digest = image_parts(build['image'])
    require(source in ('localhost:17350', '127.0.0.1:17350'), 'copy source must be the Foundry loopback registry')
    target = '127.0.0.1:17450'
    with registry_request(f'http://{source}/v2/{repository}/manifests/{digest}', headers={'Accept': MANIFEST_TYPES}) as response:
        body = read_metadata(response); content_type = response.headers.get('Content-Type', '').split(';')[0]
    require('sha256:' + hashlib.sha256(body).hexdigest() == digest, 'source manifest digest mismatch')
    require(content_type in MANIFEST_TYPES.split(', '), 'source artifact must be a single platform image manifest')
    manifest = json.loads(body)
    config_digest = manifest['config']['digest']
    require(bool(DIGEST.fullmatch(config_digest)), 'invalid config digest')
    with registry_request(f'http://{source}/v2/{repository}/blobs/{config_digest}') as response:
        config_body = read_metadata(response)
    require('sha256:' + hashlib.sha256(config_body).hexdigest() == config_digest, 'source config digest mismatch')
    config = json.loads(config_body); labels = config.get('config', {}).get('Labels') or {}
    require(config.get('architecture') == 'arm64' and config.get('os') == 'linux' and labels.get('org.opencontainers.image.revision') == build['built_commit'] and labels.get('sh.horde.tree') == build['tree_sha'] and labels.get('sh.horde.recipe') == build['recipe_hash'] and labels.get('sh.horde.component') == build['component'], 'registry artifact provenance does not match its build receipt')
    for descriptor in [manifest['config']] + manifest['layers']:
        blob = descriptor['digest']; size = descriptor['size']
        require(bool(DIGEST.fullmatch(blob)) and isinstance(size, int) and 0 <= size <= MAX_BLOB, 'invalid artifact blob')
        try:
            with registry_request(f'http://{target}/v2/{repository}/blobs/{blob}', method='HEAD'):
                continue
        except urllib.error.HTTPError as error:
            if error.code != 404: raise
        with tempfile.TemporaryFile() as stream:
            actual = hashlib.sha256(); written = 0
            with registry_request(f'http://{source}/v2/{repository}/blobs/{blob}') as response:
                while True:
                    part = response.read(1024**2)
                    if not part: break
                    written += len(part); require(written <= size, 'source blob exceeds declared size')
                    actual.update(part); stream.write(part)
            require(written == size and 'sha256:' + actual.hexdigest() == blob, 'source blob digest mismatch')
            with registry_request(f'http://{target}/v2/{repository}/blobs/uploads/', method='POST', data=b'') as response:
                location = urllib.parse.urljoin(f'http://{target}', response.headers['Location'])
            upload = urllib.parse.urlparse(location)
            require(upload.scheme == 'http' and upload.netloc == target and upload.path.startswith(f'/v2/{repository}/blobs/uploads/'), 'registry upload redirected outside Local')
            separator = '&' if upload.query else '?'; stream.seek(0)
            with registry_request(location + separator + urllib.parse.urlencode({'digest': blob}), method='PUT', data=stream, headers={'Content-Type': 'application/octet-stream', 'Content-Length': str(size)}): pass
    with registry_request(f'http://{target}/v2/{repository}/manifests/{digest}', method='PUT', data=body, headers={'Content-Type': content_type}): pass
    with registry_request(f'http://{target}/v2/{repository}/manifests/{digest}', headers={'Accept': MANIFEST_TYPES}) as response:
        require('sha256:' + hashlib.sha256(read_metadata(response)).hexdigest() == digest, 'copied manifest digest changed')
    return f'{target}/{repository}@{digest}'


def verify_running_component(component, image):
    container = local_stack.scoped_container('local', component)
    fields = '{"configured":{{json .Config.Image}},"image_id":{{json .Image}},"running":{{json .State.Running}}}'
    info = json.loads(local_stack.run(['docker', 'inspect', '--format', fields, container], capture=True))
    actual = json.loads(local_stack.run(['docker', 'image', 'inspect', '--format', '{{json .Id}}', image], capture=True))
    require(info.get('configured') == image and info.get('image_id') == actual and info.get('running') is True, 'Local running component differs from promoted artifact')


def deploy_component(local_state, component):
    """Replace only the pinned service; the caller holds Local's state lease."""
    require(component in COMPONENTS, 'component is not allowlisted')
    lock = json.loads((local_state / 'images.json').read_text())
    stack = local_stack.render('local', local_state, lock)
    require(component in stack['services']
            and stack['services'][component].get('image') == lock['images'][component],
            'rendered service differs from the pinned component')
    local_stack.check_disk(local_state)
    local_stack.check_docker_disk('local', 4)
    local_stack.write_private(local_state / 'compose.json', stack)
    local_stack.run(local_stack.compose_command('local', local_state) +
                    ['up', '-d', '--no-deps', '--no-build', '--pull', 'never', component])


def promote(foundry_state, local_state, component, release_key, build, expected_manifest_hash, promotion_key):
    foundry_state, local_state = Path(foundry_state).resolve(), Path(local_state).resolve()
    require(bool(KEY.fullmatch(promotion_key)), 'invalid promotion idempotency key')
    local_credentials = json.loads((local_state / 'credentials.json').read_text())
    require(local_credentials.get('scope') == 'local', 'destination state is not Local')
    release = fetch_release(foundry_state, release_key)
    require(release.get('idempotency_key') == release_key, 'release response identity changed')
    association = validate_association(component, release, build)
    request_hash = manifest_hash({'component': component, 'release': release, 'build': build, 'expected_manifest_hash': expected_manifest_hash})
    path = local_state / 'promotions' / (promotion_key + '.json')
    with local_stack.state_lease(local_state):
        current = local_stack.validate_lock(json.loads((local_state / 'images.json').read_text()))
        _, repository, digest = image_parts(build['image'])
        image = f'127.0.0.1:17450/{repository}@{digest}'
        prior = json.loads(path.read_text()) if path.exists() else None
        if prior:
            require(prior['request_hash'] == request_hash, 'promotion key already bound to a different request')
            require(manifest_hash(current) in (prior['previous_manifest_hash'], prior['manifest_hash']), 'Local manifest changed during promotion')
            if prior['state'] == 'succeeded':
                require(manifest_hash(current) == prior['manifest_hash'], 'Local manifest changed after promotion')
                return prior
        else:
            require(manifest_hash(current) == expected_manifest_hash, 'Local manifest changed before promotion')
        candidate = candidate_lock(current, component, image)
        record = prior or {'schema_version': 1, 'promotion_key': promotion_key, 'request_hash': request_hash, 'component': component, 'previous_manifest_hash': expected_manifest_hash, 'manifest_hash': manifest_hash(candidate), 'image': image, 'association': association}
        record['state'] = 'pending'; atomic_private(path, record)
        try:
            local_stack.check_disk(local_state)
            copied = copy_artifact(build); require(copied == image, 'copied artifact identity differs')
            local_stack.run(['docker', 'pull', image])
            # Check the current lock again immediately before replacement, under the shared lease.
            observed = json.loads((local_state / 'images.json').read_text())
            require(manifest_hash(observed) == manifest_hash(current), 'Local manifest changed during artifact preparation')
            atomic_private(local_state / 'images.json', candidate)
            deploy_component(local_state, component)
            verify_running_component(component, image)
            health = local_stack.status('local', local_state)
            require(health.get('all_endpoints_healthy') is True, 'Local health verification failed')
            record['state'] = 'succeeded'; record['health'] = health['endpoints'] if 'endpoints' in health else {}
            record.pop('reason', None)
        except (ValueError, OSError, urllib.error.URLError, local_stack.subprocess.CalledProcessError):
            record['state'] = 'retryable_failure'; record['reason'] = 'artifact preparation, deployment, or health verification failed'
        atomic_private(path, record)
        return record


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--foundry-state', type=Path, required=True)
    parser.add_argument('--local-state', type=Path, required=True)
    parser.add_argument('--component', choices=COMPONENTS, required=True)
    parser.add_argument('--release-key', required=True)
    parser.add_argument('--build-receipt', type=Path, required=True)
    parser.add_argument('--expected-manifest-hash', required=True)
    parser.add_argument('--promotion-key', required=True)
    args = parser.parse_args()
    result = promote(args.foundry_state, args.local_state, args.component, args.release_key, json.loads(args.build_receipt.read_text()), args.expected_manifest_hash, args.promotion_key)
    print(json.dumps(result, indent=2))
    if result['state'] != 'succeeded': raise SystemExit(1)


if __name__ == '__main__': main()
