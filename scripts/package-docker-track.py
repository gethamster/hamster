#!/usr/bin/env python3
"""Verify component archives in existing Docker images and generate target metadata.

This does not build, pull, publish, or change running installations. Inspection
uses temporary stopped containers, removed after reading their files.
"""
import argparse
import hashlib
import json
from pathlib import Path, PurePosixPath
import re
import stat
import subprocess
import tarfile
import tempfile
import uuid
import unicodedata
from urllib.parse import urlsplit

LIMIT = 2 * 1024**2
ARTIFACT_LIMIT = 2 * 1024**3
HEX = re.compile(r'[0-9a-f]{64}\Z')


def require(condition, message):
    if not condition:
        raise ValueError(message)


def unique(pairs):
    value = {}
    for key, item in pairs:
        require(key not in value, 'duplicate JSON key')
        value[key] = item
    return value


def load(path):
    require(path.is_file() and not path.is_symlink() and path.stat().st_size <= LIMIT,
            'metadata must be a bounded regular file')
    return json.loads(path.read_bytes(), object_pairs_hook=unique)


def relative(path):
    require(isinstance(path, str) and 0 < len(path) <= 2048
            and not any(unicodedata.category(char) == 'Cc' for char in path), 'invalid placement path')
    parts = path.split('/')
    require(all(part and part not in ('.', '..') for part in parts)
            and not PurePosixPath(path).is_absolute(), 'placement path must be canonical and relative')
    return path


def identity(stream):
    digest, size = hashlib.sha256(), 0
    while chunk := stream.read(64 * 1024):
        size += len(chunk)
        digest.update(chunk)
    return {'sha256': digest.hexdigest(), 'bytes': size}


def image_identity(record):
    uri = record['image']
    require(isinstance(uri, str) and '@sha256:' in uri, 'image must be digest pinned')
    _, digest = uri.rsplit('@sha256:', 1)
    parsed = urlsplit('oci://' + uri)
    require(HEX.fullmatch(digest) and not parsed.username and not parsed.password
            and not parsed.query and not parsed.fragment
            and (parsed.hostname in ('ghcr.io', 'docker.io')
                 or (parsed.hostname or '').endswith('-docker.pkg.dev')), 'unapproved image identity')
    require(isinstance(record.get('imageId'), str) and record['imageId'].startswith('sha256:')
            and HEX.fullmatch(record['imageId'][7:]), 'image content identity missing')


def canonical_image(reference):
    name, digest = reference.rsplit('@sha256:', 1)
    if '/' not in name:
        name = 'docker.io/library/' + name
    elif '.' not in name.split('/')[0] and ':' not in name.split('/')[0]:
        name = 'docker.io/' + name
    return name + '@sha256:' + digest


def archive_files(path, expected):
    require(path.is_file() and not path.is_symlink(), 'component archive must be a regular file')
    require(path.stat().st_size == expected['bytes'], 'component archive length differs from root pin')
    with path.open('rb') as stream:
        require(identity(stream) == {'sha256': expected['sha256'], 'bytes': expected['bytes']},
                'component archive differs from root pin')
    files, members, expanded = {}, set(), 0
    with tarfile.open(path, 'r:gz') as archive:
        for member in archive:
            name = member.name.removeprefix('./').rstrip('/')
            if member.isdir() and name in ('', '.'):
                continue
            relative(name)
            require(member.isfile() or member.isdir(), 'component archive contains a link or special file')
            require(name not in members, 'duplicate component archive member')
            members.add(name)
            if member.isdir():
                continue
            require(name not in files and len(files) < 32768 and member.mode <= 0o777,
                    'duplicate, oversized, or privileged archive inventory')
            require(all(not name.startswith(prior + '/') and not prior.startswith(name + '/')
                        for prior in files), 'overlapping component archive files')
            expanded += member.size
            require(0 <= member.size <= ARTIFACT_LIMIT and expanded <= 8 * 1024**3,
                    'expanded component archive exceeds bounds')
            with archive.extractfile(member) as stream:
                files[name] = dict(identity(stream), mode=member.mode)
    require(files, 'component archive is empty')
    return files


def validate_metadata(value, selected, target):
    """Check a signed target's bindings without inspecting Docker or source files."""
    require(target == 'docker-linux-arm64' and set(value) == {'schemaVersion', 'distribution', 'components'}
            and type(value['schemaVersion']) is int and value['schemaVersion'] == 2, 'unsupported Docker target metadata')
    distribution = value['distribution']
    require(type(distribution.get('schemaVersion')) is int and distribution.get('schemaVersion') == 1 and distribution.get('repository') == 'gethamster/system'
            and distribution.get('compositionProfile') == 'host-docker'
            and '_system_target_manifest_sha256' not in distribution, 'invalid embedded distribution')
    images = distribution['images']
    for image in images.values():
        image_identity(image)
    required = selected['targets'][target]['components']
    require(len(required) == len(set(required)) and set(value['components']) == set(required),
            'component set differs from root')
    if 'studio' in required:
        require(distribution.get('applications', {}).get('studio', {}).get('sourceCommit')
                == selected['components']['studio']['source_commit'], 'Studio application source differs from root')
    if 'agent' in required:
        scopes = distribution.get('applications', {}).get('agent', {})
        require(isinstance(scopes, dict) and scopes and all(
            isinstance(scope, dict) and scope.get('sourceCommit') == selected['components']['agent']['source_commit']
            for scope in scopes.values()), 'Agent application source differs from root')
    claims, used, count = {}, set(), 0
    for name, binding in value['components'].items():
        require(set(binding) == {'version', 'source_commit', 'artifact', 'placements'}, 'invalid component binding')
        component = selected['components'][name]
        require(binding['version'] == component['version'] and binding['source_commit'] == component['source_commit']
                and binding['artifact'] == component['artifacts'][target], 'component binding differs from root')
        require(binding['artifact']['uri'].endswith('.tar.gz')
                and not binding['artifact']['uri'].startswith('oci:'), 'component requires an archive')
        require(binding['placements'], 'component has no placements')
        sources = {}
        for placement in binding['placements']:
            require(set(placement) == {'image', 'files'} and placement['image'] in images
                    and placement['files'], 'invalid component placement')
            identity = images[placement['image']]['imageId']
            used.add(identity)
            for file in placement['files']:
                require(set(file) == {'archivePath', 'imagePath', 'sha256', 'bytes', 'mode'}, 'invalid file binding')
                relative(file['archivePath'])
                relative(file['imagePath'])
                require(HEX.fullmatch(file['sha256']) and type(file['bytes']) is int
                        and 0 <= file['bytes'] <= ARTIFACT_LIMIT and type(file['mode']) is int
                        and 0 <= file['mode'] <= 0o777, 'invalid file identity')
                source = (file['sha256'], file['bytes'], file['mode'])
                require(file['archivePath'] not in sources or sources[file['archivePath']] == source,
                        'archive file has inconsistent placements')
                sources[file['archivePath']] = source
                prior = claims.setdefault(identity, [])
                path = file['imagePath']
                require(all(path != previous and not path.startswith(previous + '/')
                            and not previous.startswith(path + '/') for previous in prior), 'overlapping file ownership')
                prior.append(path)
                count += 1
                require(count <= 32768, 'too many file bindings')
    require(used == {image['imageId'] for image in images.values()}, 'image has no component provenance')
    require(len(encode(value)) <= LIMIT, 'target metadata exceeds limit')


def generate(root, track, target, distribution, placements, archives, read_image_file):
    require(target == 'docker-linux-arm64', 'unsupported Docker target')
    selected = root['tracks'][track]
    required = selected['targets'][target]['components']
    require(set(placements) == set(required) and len(required) == len(set(required)),
            'placement component set differs from track')
    require(type(distribution.get('schemaVersion')) is int and distribution.get('schemaVersion') == 1 and distribution.get('repository') == 'gethamster/system'
            and distribution.get('compositionProfile') == 'host-docker'
            and '_system_target_manifest_sha256' not in distribution,
            'complete host-Docker distribution required')
    images = distribution['images']
    require(images, 'distribution has no images')
    for image in images.values():
        image_identity(image)
    components, claims, used_images, readbacks = {}, {}, set(), []
    count = 0
    for name in sorted(required):
        component = selected['components'][name]
        pin = component['artifacts'][target]
        parsed = urlsplit(pin['uri'])
        require(set(pin) == {'uri', 'sha256', 'bytes'} and isinstance(pin['sha256'], str)
                and HEX.fullmatch(pin['sha256']) and type(pin['bytes']) is int
                and 0 < pin['bytes'] <= ARTIFACT_LIMIT, 'invalid component archive identity')
        require(isinstance(component['source_commit'], str)
                and re.fullmatch('[0-9a-f]{40}', component['source_commit'])
                and isinstance(component['version'], str) and component['version'], 'invalid component source identity')
        require(parsed.path.endswith('.tar.gz')
                and not parsed.query and not parsed.fragment and not parsed.username and not parsed.password,
                'component must reference an immutable archive')
        require((parsed.scheme == 'gs' and pin['uri'].startswith('gs://oss-foundry-system-artifacts/releases/'))
                or (parsed.scheme == 'https' and parsed.hostname == 'github.com'
                    and re.fullmatch('/gethamster/[^/]+/releases/download/[A-Za-z0-9._-]+/[A-Za-z0-9._-]+', parsed.path)),
                'component archive is outside approved release sources')
        archive = archives / relative(PurePosixPath(parsed.path).name)
        inventory = archive_files(archive, pin)
        observed, output = set(), []
        require(placements[name], 'component has no image placements')
        for placement in placements[name]:
            require(set(placement) == {'image', 'paths'} and placement['image'] in images,
                    'invalid image placement')
            image = images[placement['image']]
            used_images.add(image['imageId'])
            files = []
            for source, destination in sorted(placement['paths'].items()):
                relative(source)
                relative(destination)
                require(source in inventory, 'placement names a file outside the component archive')
                key = image['imageId']
                prior = claims.setdefault(key, [])
                require(all(path != destination and not path.startswith(destination + '/')
                            and not destination.startswith(path + '/') for path in prior),
                        'overlapping in-image ownership')
                prior.append(destination)
                expected = inventory[source]
                readbacks.append((image, destination, expected))
                observed.add(source)
                files.append(dict(expected, archivePath=source, imagePath=destination))
                count += 1
                require(count <= 32768, 'too many component placements')
            require(files, 'image placement has no files')
            output.append({'image': placement['image'], 'files': files})
        require(observed == set(inventory), 'component archive is not completely represented in images')
        components[name] = {'version': component['version'], 'source_commit': component['source_commit'],
                            'artifact': pin, 'placements': output}
    require(used_images == {record['imageId'] for record in images.values()}, 'image has no component provenance')
    result = {'schemaVersion': 2, 'distribution': distribution, 'components': components}
    validate_metadata(result, selected, target)
    # Reject all malformed input and ownership conflicts before inspecting any container.
    for image, path, expected in readbacks:
        require(read_image_file(image, path) == expected,
                'in-image file differs from pinned component archive')
    return result


def encode(value):
    return json.dumps(value, sort_keys=True, separators=(',', ':'), ensure_ascii=False).encode()


class DockerFiles:
    def __init__(self, images):
        self.containers = {}
        self.images = list(images)
        self.verified = False

    def __enter__(self):
        return self

    def __exit__(self, kind, error, traceback):
        failures = []
        for container in self.containers.values():
            result = subprocess.run(['docker', 'rm', '-v', container], stdout=subprocess.DEVNULL)
            if result.returncode:
                failures.append(container)
        if failures:
            raise RuntimeError('Cannot remove owned inspection containers: ' + ', '.join(failures)) from error

    def __call__(self, image, path):
        image_identity(image)
        relative(path)
        reference = image['image']
        if not self.verified:
            for expected in self.images:
                image_identity(expected)
                metadata = json.loads(subprocess.check_output(['docker', 'image', 'inspect', expected['image']]))
                require(len(metadata) == 1 and metadata[0]['Id'] == expected['imageId']
                        and metadata[0]['Os'] == 'linux' and metadata[0]['Architecture'] == 'arm64'
                        and canonical_image(expected['image']) in
                        [canonical_image(value) for value in metadata[0].get('RepoDigests', [])],
                        'loaded image identity differs')
            self.verified = True
        if reference not in self.containers:
            container = 'system-track-inspect-' + uuid.uuid4().hex
            self.containers[reference] = container
            subprocess.check_output(['docker', 'create', '--name', container, '--network', 'none', '--restart', 'no', '--read-only',
                                     '--entrypoint', '/bin/true', image['imageId']])
        with tempfile.TemporaryDirectory(prefix='system-image-file-') as temporary:
            destination = Path(temporary) / 'file'
            subprocess.run(['docker', 'cp', self.containers[reference] + ':/' + path, str(destination)],
                           check=True, stdout=subprocess.DEVNULL)
            metadata = destination.lstat()
            require(stat.S_ISREG(metadata.st_mode), 'in-image component path is not a regular file')
            with destination.open('rb') as stream:
                return dict(identity(stream), mode=stat.S_IMODE(metadata.st_mode))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for argument in ('manifest', 'distribution', 'placements', 'archives', 'output'):
        parser.add_argument('--' + argument, type=Path, required=True)
    parser.add_argument('--track', default='developer-preview')
    parser.add_argument('--target', default='docker-linux-arm64')
    args = parser.parse_args()
    require(not args.output.exists(), 'refusing to overwrite existing target metadata')
    distribution = load(args.distribution)
    with DockerFiles(distribution['images'].values()) as files:
        result = generate(load(args.manifest), args.track, args.target, distribution,
                          load(args.placements), args.archives, files)
    with args.output.open('xb') as output:
        output.write(encode(result))
    print(json.dumps({'target': args.target, 'sha256': hashlib.sha256(encode(result)).hexdigest(),
                      'bytes': len(encode(result)), 'built': False, 'published': False}))


if __name__ == '__main__':
    main()
