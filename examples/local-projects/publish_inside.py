#!/usr/bin/env python3
"""Run through Deliver, against Local's build daemon; JSON request on stdin."""
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time
import urllib.error
import urllib.request
import uuid


def invoke(command, *, cwd=None, capture=False):
    result = subprocess.run(command, cwd=cwd, stdout=subprocess.PIPE if capture else sys.stderr,
                            stderr=sys.stderr, text=True)
    if result.returncode:
        raise ValueError('explicit sandbox build command failed')
    return result.stdout.strip() if capture else ''


def validate_request(request):
    scope = request.get('scope', 'local')
    project = request['project_slug']
    project_id = request['project_id']
    component = request.get('component')
    permitted = (scope == 'local' and project in ('hello', 'calculator', 'notes') and component is None) or (scope == 'foundry' and project == 'system' and component == 'signals')
    expected = str(uuid.uuid5(uuid.NAMESPACE_URL, f'https://horde.sh/installations/{scope}/projects/{project}'))
    if not permitted or project_id != expected:
        raise ValueError('publication scope, project, or component is not allowed')
    if not re.fullmatch(r'[A-Za-z0-9._-]+', request['run_id']):
        raise ValueError('invalid Run identity')
    recipe_path = Path(request.get('dockerfile', 'Dockerfile'))
    if recipe_path.is_absolute() or '..' in recipe_path.parts or not recipe_path.parts:
        raise ValueError('recipe must be a relative committed path')
    return scope, project, project_id, component, str(recipe_path)


def artifact_identity(request):
    scope, project, _, component, dockerfile = validate_request(request)
    commit = request['built_commit']
    if not re.fullmatch(r'[0-9a-f]{40}|[0-9a-f]{64}', commit):
        raise ValueError('full commit identity required')
    for name in ('builder_image', 'runtime_image'):
        if not re.fullmatch(r'[^@\s]+@sha256:[0-9a-f]{64}', request[name]):
            raise ValueError('builder and runtime require immutable digests')
    recipe = hashlib.sha256(json.dumps({'component': component, 'dockerfile': dockerfile,
        **{name: request[name] for name in ('builder_image', 'runtime_image')}}, sort_keys=True).encode()).hexdigest()
    return f'registry:5000/{scope}/{project}:git-{commit}-{recipe[:16]}', recipe


def image_metadata(tag):
    result = subprocess.run(['docker', 'image', 'inspect', tag], stdout=subprocess.PIPE,
                            stderr=subprocess.DEVNULL, text=True)
    return json.loads(result.stdout)[0] if result.returncode == 0 else None


def registry_digest(tag):
    repository, version = tag.removeprefix('registry:5000/').rsplit(':', 1)
    request = urllib.request.Request(
        f'http://registry:5000/v2/{repository}/manifests/{version}', method='HEAD',
        headers={'Accept': ', '.join((
            'application/vnd.oci.image.manifest.v1+json',
            'application/vnd.docker.distribution.manifest.v2+json',
            'application/vnd.oci.image.index.v1+json',
            'application/vnd.docker.distribution.manifest.list.v2+json'))})
    try:
        with urllib.request.urlopen(request, timeout=10) as response:
            digest = response.headers.get('Docker-Content-Digest')
    except urllib.error.HTTPError as error:
        if error.code == 404:
            return None
        raise ValueError('scoped registry manifest probe failed') from None
    except urllib.error.URLError:
        raise ValueError('scoped registry manifest probe failed') from None
    if not digest or not re.fullmatch(r'sha256:[0-9a-f]{64}', digest):
        raise ValueError('scoped registry did not return an immutable manifest digest')
    return digest


def published_reuse(tag, metadata, digest):
    if not metadata or not digest:
        return False
    repository = tag.rsplit(':', 1)[0]
    return f'{repository}@{digest}' in metadata.get('RepoDigests', [])


def publication_state(tag):
    metadata = image_metadata(tag)
    digest = registry_digest(tag)
    if digest and not published_reuse(tag, metadata, digest):
        # A push may have succeeded before the response was lost. Pull the
        # registry's exact tag and verify its digest/labels before reuse.
        invoke(['docker', 'pull', tag])
        metadata = image_metadata(tag)
        if not published_reuse(tag, metadata, digest):
            raise ValueError('scoped registry tag could not be reconciled')
    return metadata, digest


def inspect_reuse(request):
    if os.environ.get('DOCKER_HOST') != 'tcp://sandbox-docker:2375':
        raise ValueError('publication requires this installation sandbox build daemon')
    tag, _ = artifact_identity(request)
    metadata, digest = publication_state(tag)
    return published_reuse(tag, metadata, digest)


def require_new_build_admission(request, already_published):
    if already_published:
        return
    decision = request.get('registry_admission') or {}
    if (decision.get('scope') != request['scope'] or decision.get('admitted') is not True
            or not isinstance(decision.get('checked_at'), (int, float))
            or not 0 <= time.time()-decision['checked_at'] <= 60):
        raise ValueError('new artifact build requires a fresh scoped registry admission')


def publish(request):
    scope, project, project_id, component, dockerfile = validate_request(request)
    run_id = request['run_id']
    commit, tree = request['built_commit'], request['tree_sha']
    if not all(re.fullmatch(r'[0-9a-f]{40}|[0-9a-f]{64}', value) for value in (commit, tree)):
        raise ValueError('full commit and tree identities required')
    if os.environ.get('DOCKER_HOST') != 'tcp://sandbox-docker:2375':
        raise ValueError('publication requires this installation sandbox build daemon')
    repo = Path('/data/horde/projects') / project_id / 'workspaces' / run_id / 'integrated'
    if invoke(['git', 'rev-parse', 'HEAD'], cwd=repo, capture=True) != commit:
        raise ValueError('integrated head changed before publication')
    if invoke(['git', 'rev-parse', commit+'^{tree}'], cwd=repo, capture=True) != tree:
        raise ValueError('integrated tree differs from requested checkpoint')
    started = time.monotonic()
    tag, recipe = artifact_identity(request)
    lock = Path('/cache/target/.artifact-publish.lock')
    with lock.open('a') as lease:
        fcntl.flock(lease, fcntl.LOCK_EX | fcntl.LOCK_NB)
        with tempfile.TemporaryDirectory(prefix='local-artifact-') as directory:
            if shutil.disk_usage(directory).free < 4 * 2**30:
                raise ValueError('disk pressure: publication admission paused')
            with tempfile.TemporaryFile() as stream:
                subprocess.run(['git', 'archive', commit], cwd=repo, stdout=stream, check=True)
                stream.seek(0)
                with tarfile.open(fileobj=stream) as archive:
                    for member in archive.getmembers():
                        path = Path(member.name)
                        if path.is_absolute() or '..' in path.parts or not (member.isfile() or member.isdir()):
                            raise ValueError('unsafe source archive')
                        archive.extract(member, directory)
            if not (Path(directory)/dockerfile).is_file():
                raise ValueError('checkpoint lacks committed build recipe')
            existing, remote_digest = publication_state(tag)
            reused = existing is not None
            already_published = published_reuse(tag, existing, remote_digest)
            require_new_build_admission(request, already_published)
            if not reused:
                invoke(['docker', 'buildx', 'build', '--load', '--platform', 'linux/arm64',
                        '--label', 'org.opencontainers.image.revision='+commit,
                        '--label', 'sh.horde.tree='+tree, '--label', 'sh.horde.recipe='+recipe,
                        '--file', dockerfile,
                        *(['--label', 'sh.horde.component='+component] if component else []),
                        '--build-arg', 'BUILDER_IMAGE='+request['builder_image'],
                        '--build-arg', 'RUNTIME_IMAGE='+request['runtime_image'],
                        '--build-arg', 'BUILT_COMMIT='+commit,
                        '--build-arg', 'SOURCE_TREE='+tree, '-t', tag, '.'], cwd=directory)
            metadata = json.loads(invoke(['docker', 'image', 'inspect', tag], capture=True))[0]
            labels = metadata['Config'].get('Labels') or {}
            if metadata['Architecture'] != 'arm64' or metadata['Os'] != 'linux' or labels.get('org.opencontainers.image.revision') != commit or labels.get('sh.horde.tree') != tree or labels.get('sh.horde.recipe') != recipe or (component and labels.get('sh.horde.component') != component):
                raise ValueError('cached artifact provenance mismatch')
            if not already_published:
                invoke(['docker', 'push', tag])
            metadata = json.loads(invoke(['docker', 'image', 'inspect', tag], capture=True))[0]
            images = [value for value in metadata.get('RepoDigests', []) if value.startswith(f'registry:5000/{scope}/{project}@sha256:')]
            if len(images) != 1:
                raise ValueError('published immutable image identity is ambiguous')
            return {'schema_version': 1, 'scope': scope, 'project_id': project_id, 'project_slug': project, 'component': component, 'run_id': run_id,
                    'built_commit': commit, 'tree_sha': tree, 'image': images[0],
                    'artifact_digest': images[0].split('@', 1)[1], 'platform': 'linux/arm64',
                    'recipe_hash': recipe, 'reused': reused,
                    'publication_reused': already_published,
                    'wall_seconds': round(time.monotonic()-started, 3)}


if __name__ == '__main__':
    try:
        request = json.load(sys.stdin)
        if request.pop('mode', None) == 'probe':
            print(json.dumps({'reused': inspect_reuse(request)}))
        else:
            print(json.dumps(publish(request)))
    except (ValueError, KeyError, OSError, subprocess.SubprocessError):
        raise SystemExit('Local sandbox artifact publication failed; inspect scoped build logs') from None
