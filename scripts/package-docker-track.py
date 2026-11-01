#!/usr/bin/env python3
"""Verify component archives in existing Docker images and generate target metadata.

This does not build, pull, publish, or change running installations. Inspection
uses temporary stopped containers, removed after reading their files.
"""
import argparse
import copy
import track_catalog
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


def archive_files(path, expected, directories=False):
    require(path.is_file() and not path.is_symlink(), 'component archive must be a regular file')
    require(path.stat().st_size == expected['bytes'], 'component archive length differs from root pin')
    with path.open('rb') as stream:
        require(identity(stream) == {'sha256': expected['sha256'], 'bytes': expected['bytes']},
                'component archive differs from root pin')
    files, members, expanded = {}, set(), 0
    file_names, parents = set(), set()
    with tarfile.open(path, 'r:gz') as archive:
        for member in archive:
            name = member.name.removeprefix('./').rstrip('/')
            if member.isdir() and name in ('', '.'):
                continue
            relative(name)
            require(member.isfile() or member.isdir(), 'component archive contains a link or special file')
            require(name not in members, 'duplicate component archive member')
            members.add(name)
            ancestors = ['/'.join(name.split('/')[:index]) for index in range(1, len(name.split('/')))]
            require(not any(parent in file_names for parent in ancestors)
                    and (member.isdir() or name not in parents), 'overlapping component archive files')
            parents.update(ancestors)
            if member.isdir():
                if directories:
                    require(member.mode <= 0o777, 'privileged archive directory')
                    files[name] = {'kind': 'directory', 'mode': member.mode}
                continue
            require(name not in files and len(files) < 300000 and member.mode <= 0o777,
                    'duplicate, oversized, or privileged archive inventory')
            file_names.add(name)
            expanded += member.size
            require(0 <= member.size <= ARTIFACT_LIMIT and expanded <= 8 * 1024**3,
                    'expanded component archive exceeds bounds')
            with archive.extractfile(member) as stream:
                files[name] = dict(identity(stream), mode=member.mode, **({'kind': 'file'} if directories else {}))
    require(files, 'component archive is empty')
    return files


def tree_identity(entries):
    """Hash canonical relative entry records, including directory modes and file bytes."""
    require(0 < len(entries) <= 300000, 'tree entry count exceeds bounds')
    normalized = dict(entries)
    for path, record in entries.items():
        relative(path)
        parts = path.split('/')[:-1]
        for length in range(1, len(parts) + 1):
            parent = '/'.join(parts[:length])
            normalized.setdefault(parent, {'kind': 'directory', 'mode': 0o755})
            require(normalized[parent]['kind'] == 'directory', 'tree file overlaps directory')
        require(record.get('kind') in ('file', 'directory') and type(record.get('mode')) is int
                and 0 <= record['mode'] <= 0o777, 'invalid tree entry')
        if record['kind'] == 'file':
            require(set(record) == {'kind', 'mode', 'sha256', 'bytes'} and HEX.fullmatch(record['sha256'])
                    and type(record['bytes']) is int and 0 <= record['bytes'] <= ARTIFACT_LIMIT,
                    'invalid tree file')
        else:
            require(set(record) == {'kind', 'mode'}, 'invalid tree directory')
    count = sum(item['kind'] == 'file' for item in normalized.values())
    size = sum(item.get('bytes', 0) for item in normalized.values())
    require(0 < count <= 300000 and len(normalized) <= 300000 and size <= 8 * 1024**3,
            'tree content exceeds bounds')
    return {'sha256': hashlib.sha256(encode(normalized)).hexdigest(), 'fileCount': count, 'bytes': size}


def selected_tree(inventory, root):
    require(root == '.' or relative(root), 'invalid archive tree root')
    prefix = '' if root == '.' else root + '/'
    return {path[len(prefix):]: value for path, value in inventory.items() if path.startswith(prefix)}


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
    claims, count = {}, 0
    for name, binding in value['components'].items():
        require(set(binding) == {'version', 'source_commit', 'artifact', 'placements'}, 'invalid component binding')
        component = selected['components'][name]
        require(binding['version'] == component['version'] and binding['source_commit'] == component['source_commit']
                and binding['artifact'] == component['artifacts'][target], 'component binding differs from root')
        require(binding['artifact']['uri'].endswith('.tar.gz')
                and not binding['artifact']['uri'].startswith('oci:'), 'component requires an archive')
        require(binding['placements'], 'component has no placements')
        sources, trees = {}, {}
        for placement in binding['placements']:
            require(set(placement) in ({'image', 'files'}, {'image', 'tree'})
                    and placement['image'] in images, 'invalid component placement')
            identity = images[placement['image']]['imageId']
            prior = claims.setdefault(identity, [])
            if 'tree' in placement:
                tree = placement['tree']
                require(set(tree) == {'archiveRoot', 'imageRoot', 'sha256', 'fileCount', 'bytes'}, 'invalid tree binding')
                require(tree['archiveRoot'] == '.' or relative(tree['archiveRoot']), 'invalid archive tree root')
                path = relative(tree['imageRoot'])
                require(HEX.fullmatch(tree['sha256']) and type(tree['fileCount']) is int
                        and 1 <= tree['fileCount'] <= 300000 and type(tree['bytes']) is int
                        and 0 <= tree['bytes'] <= 8 * 1024**3, 'invalid tree identity')
                summary = (tree['sha256'], tree['fileCount'], tree['bytes'])
                require(tree['archiveRoot'] not in trees or trees[tree['archiveRoot']] == summary,
                        'archive tree has inconsistent placements')
                trees[tree['archiveRoot']] = summary
                require(all(path != previous and not path.startswith(previous + '/')
                            and not previous.startswith(path + '/') for previous in prior), 'overlapping tree ownership')
                prior.append(path)
                continue
            require(placement['files'], 'empty component placement')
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
                path = file['imagePath']
                require(all(path != previous and not path.startswith(previous + '/')
                            and not previous.startswith(path + '/') for previous in prior), 'overlapping file ownership')
                prior.append(path)
                count += 1
                require(count <= 32768, 'too many file bindings')
    require(len(encode(value)) <= LIMIT, 'target metadata exceeds limit')


def canonical_scopes(distribution, placements):
    """Migrate logical scope keys; published filenames, image IDs and payloads stay exact."""
    def keys(values, images=False):
        require(isinstance(values, dict), 'invalid installation scope map')
        result = {}
        for key, value in values.items():
            renamed = ('standalone/' + key[len('foundry/'):] if images and key.startswith('foundry/')
                       else 'standalone' if not images and key == 'foundry' else key)
            require(renamed not in result, 'ambiguous installation scope')
            result[renamed] = value
        return result
    result, selected = copy.deepcopy(distribution), copy.deepcopy(placements)
    applications = result.get('applications', {})
    if 'agent' in applications:
        applications['agent'] = keys(applications['agent'])
    if 'bootstrapSources' in result:
        result['bootstrapSources'] = keys(result['bootstrapSources'])
    result['images'] = keys(result.get('images', {}), images=True)
    for rows in selected.values():
        for row in rows:
            image = row.get('image')
            if isinstance(image, str) and image.startswith('foundry/'):
                row['image'] = 'standalone/' + image[len('foundry/'):]
    return result, selected


def canonical_studio_alias(distribution):
    """Bind the installer's versioned alias to existing immutable Studio bytes."""
    result = copy.deepcopy(distribution)
    studio = result.get('applications', {}).get('studio', {})
    previous = studio.get('asset')
    if previous is None:
        return result
    version, platform = result.get('version'), result.get('platform')
    require(all(isinstance(value, str) and re.fullmatch(r'[A-Za-z0-9._-]+', value)
                for value in (version, platform)), 'invalid Studio installer identity')
    desired = f'studio-{version}-{platform}.tar.gz'
    if previous == desired:
        return result
    assets, sources = result.get('assets', {}), result.get('assetSources', {})
    require(previous in assets and isinstance(sources.get(previous), str),
            'renamed Studio installer requires its existing immutable source')
    require(desired not in assets or assets[desired] == assets[previous],
            'conflicting Studio installer alias')
    require(desired not in sources or sources[desired] == sources[previous],
            'conflicting Studio installer alias source')
    assets[desired] = assets.pop(previous)
    sources[desired] = sources.pop(previous)
    studio['asset'] = desired
    return result


def generate(root, track, target, distribution, placements, archives, read_image_file, read_image_tree=None):
    require(target == 'docker-linux-arm64', 'unsupported Docker target')
    distribution, placements = canonical_scopes(distribution, placements)
    distribution = canonical_studio_alias(distribution)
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
    components, claims, readbacks = {}, {}, []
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
        require((parsed.scheme == 'gs' and parsed.netloc and parsed.path.startswith('/releases/'))
                or (parsed.scheme == 'https' and parsed.hostname == 'github.com'
                    and re.fullmatch('/gethamster/[^/]+/releases/download/[A-Za-z0-9._-]+/[A-Za-z0-9._-]+', parsed.path)),
                'component archive is outside approved release sources')
        archive = archives / relative(PurePosixPath(parsed.path).name)
        tree_mode = any('tree' in placement for placement in placements[name])
        inventory = archive_files(archive, pin, directories=tree_mode)
        observed, output = set(), []
        require(placements[name], 'component has no image placements')
        for placement in placements[name]:
            require(set(placement) in ({'image', 'paths'}, {'image', 'tree'}) and placement['image'] in images,
                    'invalid image placement')
            image = images[placement['image']]
            if 'tree' in placement:
                tree = placement['tree']
                require(set(tree) == {'archiveRoot', 'imageRoot'}, 'invalid tree placement')
                destination = relative(tree['imageRoot'])
                tree_entries = selected_tree(inventory, tree['archiveRoot'])
                expected = tree_identity(tree_entries)
                observed.update(path if tree['archiveRoot'] == '.' else tree['archiveRoot'] + '/' + path for path in tree_entries)
                output.append({'image': placement['image'], 'tree': dict(tree, **expected)})
                readbacks.append((image, destination, expected))
                continue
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
                require(inventory[source].get('kind', 'file') == 'file', 'file placement names a directory')
                expected = {key: item for key, item in inventory[source].items() if key != 'kind'}
                readbacks.append((image, destination, expected))
                observed.add(source)
                files.append(dict(expected, archivePath=source, imagePath=destination))
                count += 1
                require(count <= 32768, 'too many component placements')
            require(files, 'image placement has no files')
            output.append({'image': placement['image'], 'files': files})
        represented = {path for path, entry in inventory.items() if entry.get('kind', 'file') == 'file'}
        require(represented.issubset(observed), 'component archive is not completely represented in images')
        components[name] = {'version': component['version'], 'source_commit': component['source_commit'],
                            'artifact': pin, 'placements': output}
    result = {'schemaVersion': 2, 'distribution': distribution, 'components': components}
    validate_metadata(result, selected, target)
    # Reject all malformed input and ownership conflicts before inspecting any container.
    for image, path, expected in readbacks:
        if 'fileCount' in expected:
            require(read_image_tree is not None, 'tree reader required')
            require(read_image_tree(image, path) == expected, 'in-image tree differs from pinned component archive')
        else:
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

    def container(self, image):
        image_identity(image)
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
        return self.containers[reference]

    def __call__(self, image, path):
        relative(path)
        container = self.container(image)
        with tempfile.TemporaryDirectory(prefix='system-image-file-') as temporary:
            destination = Path(temporary) / 'file'
            subprocess.run(['docker', 'cp', container + ':/' + path, str(destination)],
                           check=True, stdout=subprocess.DEVNULL)
            metadata = destination.lstat()
            require(stat.S_ISREG(metadata.st_mode), 'in-image component path is not a regular file')
            with destination.open('rb') as stream:
                return dict(identity(stream), mode=stat.S_IMODE(metadata.st_mode))

    def tree(self, image, path):
        relative(path)
        container = self.container(image)
        process = subprocess.Popen(['docker', 'cp', container + ':/' + path + '/.', '-'], stdout=subprocess.PIPE)
        entries, total = {}, 0
        try:
            with tarfile.open(fileobj=process.stdout, mode='r|') as archive:
                for member in archive:
                    name = member.name.removeprefix('./').rstrip('/')
                    if name in ('', '.') and member.isdir():
                        continue
                    relative(name)
                    require(name not in entries and len(entries) < 300000 and member.mode <= 0o777,
                            'invalid or oversized image tree')
                    require(member.isdir() or member.isfile(), 'image tree contains link or special file')
                    total += member.size
                    require(total <= 8 * 1024**3 and member.size <= ARTIFACT_LIMIT,
                            'image tree expanded content exceeds bound')
                    if member.isdir():
                        entries[name] = {'kind': 'directory', 'mode': member.mode}
                    else:
                        with archive.extractfile(member) as stream:
                            entries[name] = dict(identity(stream), kind='file', mode=member.mode)
            require(process.wait(timeout=30) == 0, 'cannot inspect image tree')
            return tree_identity(entries)
        finally:
            if process.poll() is None:
                process.kill()
                process.wait()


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
        result = generate(track_catalog.resolve(load(args.manifest)), args.track, args.target, distribution,
                          load(args.placements), args.archives, files, files.tree)
    with args.output.open('xb') as output:
        output.write(encode(result))
    print(json.dumps({'target': args.target, 'sha256': hashlib.sha256(encode(result)).hexdigest(),
                      'bytes': len(encode(result)), 'built': False, 'published': False}))


if __name__ == '__main__':
    main()
