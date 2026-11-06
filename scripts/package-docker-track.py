#!/usr/bin/env python3
"""Verify Docker target metadata that is already published.

docker-linux-arm64 is no longer a System release target. `validate_metadata`
still checks the docker target listed in the signed catalog. The command-line
entry point refuses to write new target metadata. Validation reads only the
supplied metadata and does not inspect images or component archives.
"""
import json
from pathlib import PurePosixPath
import re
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


def relative(path):
    require(isinstance(path, str) and 0 < len(path) <= 2048
            and not any(unicodedata.category(char) == 'Cc' for char in path), 'invalid placement path')
    parts = path.split('/')
    require(all(part and part not in ('.', '..') for part in parts)
            and not PurePosixPath(path).is_absolute(), 'placement path must be canonical and relative')
    return path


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
    def revision_for(name):
        component = selected['components'][name]
        return component.get('target_revisions', {}).get(target, component)

    if 'studio' in required:
        require(distribution.get('applications', {}).get('studio', {}).get('sourceCommit')
                == revision_for('studio')['source_commit'], 'Studio application source differs from root')
    if 'agent' in required:
        scopes = distribution.get('applications', {}).get('agent', {})
        require(isinstance(scopes, dict) and scopes and all(
            isinstance(scope, dict) and scope.get('sourceCommit') == revision_for('agent')['source_commit']
            for scope in scopes.values()), 'Agent application source differs from root')
    claims, count = {}, 0
    for name, binding in value['components'].items():
        require(set(binding) == {'version', 'source_commit', 'artifact', 'placements'}, 'invalid component binding')
        component = selected['components'][name]
        revision = revision_for(name)
        require(binding['version'] == revision['version'] and binding['source_commit'] == revision['source_commit']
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


def encode(value):
    return json.dumps(value, sort_keys=True, separators=(',', ':'), ensure_ascii=False).encode()


def main():
    raise SystemExit(
        'docker-linux-arm64 is no longer a System release target. '
        'This module still verifies Docker metadata already published in the signed catalog.'
    )


if __name__ == '__main__':
    main()
