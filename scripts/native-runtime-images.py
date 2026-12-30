#!/usr/bin/env python3
"""Retained runtime archives carried beside the local OpenShell executables."""
import hashlib
import json
from pathlib import Path
import re
import shutil
import tarfile

ROOT = Path(__file__).resolve().parents[1]
LOCK = ROOT / 'distribution/native/openshell-runtime-images.json'
NAMES = ('openshell-sandbox', 'openshell-supervisor')
DIGEST = re.compile(r'sha256:[a-f0-9]{64}\Z')
PART = '[a-z0-9]+(?:[._-]+[a-z0-9]+)*'


def require(value, message):
    if not value:
        raise ValueError(message)


def sha(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def names_image(reference, name):
    """The launcher's rule (`names_image` in packages/system/src/native_sandbox/runtime_images.rs).

    The registry and path are optional: the name is a label, and no image is fetched by it.
    """
    return re.fullmatch(f'(?:{PART}(?::[0-9]+)?/)?(?:{PART}/)*{name}@sha256:[0-9a-f]{{64}}', reference) is not None


def runtime_platform(platform):
    return 'linux/arm64' if platform in ('darwin/arm64', 'linux/arm64') else 'linux/amd64'


def locked(platform):
    value = json.loads(LOCK.read_bytes())
    require(value['schema_version'] == 1, 'Unknown local runtime archive contract')
    platform = runtime_platform(platform)
    row = value['platforms'][platform]
    require(row['project_id'] == 'oss-openshell-gateway-image-' + platform.replace('/', '-'),
            'Runtime archive project differs from its platform')
    require(set(row['images']) == set(NAMES), 'Both local runtime images are required')
    require(all(names_image(row['images'][name]['index_reference'], name) for name in NAMES),
            'The launcher would refuse this runtime image name')
    return {**row, 'version': value['version']}


def image_metadata(archive, platform, expected):
    with tarfile.open(archive) as tar:
        def read(name):
            member = tar.getmember(name)
            require(member.isfile() and member.size <= 1024**2, 'Invalid runtime OCI metadata')
            return tar.extractfile(member).read()
        def blob(digest):
            require(DIGEST.fullmatch(digest), 'Invalid runtime OCI digest')
            raw = read('blobs/sha256/' + digest.split(':')[1])
            require(hashlib.sha256(raw).hexdigest() == digest.split(':')[1], 'Runtime OCI blob checksum differs')
            return json.loads(raw)
        index = json.loads(read('index.json'))
        require(len(index['manifests']) == 1, 'Runtime archive must contain one platform')
        descriptor = index['manifests'][0]
        manifest = blob(descriptor['digest'])
        config = blob(manifest['config']['digest'])
    require(config['os'] + '/' + config['architecture'] == runtime_platform(platform), 'Runtime archive architecture differs')
    labels = config['config']['Labels']
    require(labels['org.opencontainers.image.version'] == expected['version']
            and labels['dev.tryhamster.openshell.wrapper-source'] == expected['wrapper_source']
            and labels['dev.tryhamster.openshell.binary-source'] == expected['binary_source']
            and labels['dev.tryhamster.openshell.native-build'] == expected['native_build']
            and labels['dev.tryhamster.openshell.native-receipt-sha256'] == expected['native_receipt_sha256'],
            'Runtime archive provenance differs')
    return {'id': manifest['config']['digest'], 'manifest': descriptor['digest']}


def validate(directory, platform):
    expected = locked(platform)
    value = json.loads((directory / 'images.json').read_bytes())
    require(value['schema_version'] == 1 and value['platform'] == runtime_platform(platform)
            and set(value['images']) == set(NAMES), 'Local runtime bundle differs')
    for name in NAMES:
        row, pin = value['images'][name], expected['images'][name]
        require(row['file'] == name + '.oci.tar' and row['reference'] == pin['index_reference'], 'Local runtime image pin differs')
        archive = directory / row['file']
        require(not archive.is_symlink() and archive.is_file() and archive.stat().st_size == pin['size']
                and sha(archive) == pin['sha256'], 'Retained runtime archive differs')
        measured = image_metadata(archive, platform, expected)
        require(all(row[k] == measured[k] for k in ('id', 'manifest')), 'Local runtime image identity differs')
    return value


def stage(api, platform, output):
    """Controller publication reads exact successful artifacts; no registry login ships."""
    expected = locked(platform)
    reader = api.for_project('oss', expected['project_id'])
    detail = reader.json('/builds/' + expected['build_id'])
    build, result = detail['build'], detail['result']
    require(build['state'] == 'succeeded' and build['source']['commit_sha'] == expected['wrapper_source']
            and result['outcome']['status'] == 'succeeded', 'Runtime image build is not successful')
    checks = result['outcome']['checks']
    require(bool(build['configuration']['required_checks']) and {x['name'] for x in checks} == set(build['configuration']['required_checks'])
            and all(x['passed'] for x in checks), 'Runtime image checks are incomplete')
    output.mkdir(parents=True, exist_ok=True)
    images = {}
    for name in NAMES:
        pin = expected['images'][name]
        rows = [x for x in result['outcome']['artifacts'] if x['name'] == name + '.oci.tar']
        require(len(rows) == 1 and rows[0]['sha256'] == pin['sha256'] and rows[0]['size'] == pin['size'], 'Frozen runtime artifact differs')
        archive = output / rows[0]['name']
        if not archive.exists():
            reader.download(expected['build_id'], rows[0], archive)
        require(archive.stat().st_size == pin['size'] and sha(archive) == pin['sha256'], 'Downloaded runtime artifact differs')
        images[name] = {**image_metadata(archive, platform, expected), 'file': archive.name, 'reference': pin['index_reference']}
    (output / 'images.json').write_text(json.dumps({'schema_version': 1, 'platform': runtime_platform(platform), 'images': images}, sort_keys=True) + '\n')
    validate(output, platform)
    return output


def attach(root, directory, platform):
    validate(directory, platform)
    destination = root / 'runtime-images'
    require(not destination.exists(), 'Runtime bundle already exists in the payload')
    shutil.copytree(directory, destination)
    metadata = directory / 'images.json'
    return {'role': 'runtime-images', 'path': str(metadata.resolve()), 'sha256': sha(metadata), 'bytes': metadata.stat().st_size}
