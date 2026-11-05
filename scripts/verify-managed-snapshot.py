#!/usr/bin/env python3
"""Verify an OCI snapshot extends its base without changing runtime settings."""
import hashlib
import json
import re
import sys
import tarfile


def image(path):
    with tarfile.open(path) as archive:
        def read(name):
            item = archive.getmember(name)
            if not item.isfile() or item.size > 1024 * 1024:
                raise ValueError('Invalid OCI metadata entry')
            return archive.extractfile(item).read()
        def blob(descriptor):
            digest = descriptor['digest']
            if not re.fullmatch('sha256:[a-f0-9]{64}', digest):
                raise ValueError('Invalid OCI metadata digest')
            data = read('blobs/sha256/' + digest[7:])
            if hashlib.sha256(data).hexdigest() != digest[7:]:
                raise ValueError('OCI metadata digest differs')
            return json.loads(data)
        index = json.loads(read('index.json'))
        if len(index['manifests']) != 1:
            raise ValueError('Expected one platform image')
        manifest = blob(index['manifests'][0])
        config = blob(manifest['config'])
        layers = config['rootfs']['diff_ids']
        if len(layers) != len(manifest['layers']) or any(not re.fullmatch('sha256:[a-f0-9]{64}', value) for value in layers):
            raise ValueError('Invalid OCI layer identity')
        return config, layers


def verify(base_path, snapshot_path):
    base, base_layers = image(base_path)
    snapshot, layers = image(snapshot_path)
    if not base_layers or layers[:len(base_layers)] != base_layers or len(layers) <= len(base_layers):
        raise ValueError('Snapshot does not extend its retained base layers')
    for field in ('os', 'architecture', 'variant'):
        if base.get(field) != snapshot.get(field):
            raise ValueError('Snapshot platform differs from its base')
    for field in ('WorkingDir', 'User', 'Entrypoint', 'Cmd', 'Env'):
        if base['config'].get(field) != snapshot['config'].get(field):
            raise ValueError('Snapshot runtime differs from its base: ' + field)
    return {'base_layers': len(base_layers), 'snapshot_layers': len(layers), 'runtime_unchanged': True}


if __name__ == '__main__':
    print(json.dumps(verify(*sys.argv[1:]), sort_keys=True))
