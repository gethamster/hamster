#!/usr/bin/env python3
"""Generate Kubernetes metadata from root pins and read-only OCI/package proof.

With the default Docker reader, images must already be available to Docker and
only owned stopped containers are used. `--reader registry` reads the pinned
manifests, configs and Agent layers over HTTPS instead, with no Docker daemon.
This never builds, starts, signs, publishes, or changes a release track.
"""
import argparse
import track_catalog
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import subprocess
import tarfile
import tempfile
import urllib.request
import uuid
from urllib.parse import urlsplit

TARGET = 'kubernetes-linux-x86_64'
LIMIT = 2 * 1024**2
ECR_HOST = re.compile(r'([0-9]{12})[.]dkr[.]ecr[.]([a-z]{2}(?:-[a-z]+)+-[0-9]+)[.]amazonaws[.]com')
ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location('kubernetes_agent_package', ROOT / 'apps/agent/scripts/native_package.py')
agent_package = importlib.util.module_from_spec(spec)
spec.loader.exec_module(agent_package)


def require(condition, message):
    if not condition:
        raise ValueError(message)


def unique(pairs):
    value = {}
    for name, item in pairs:
        require(name not in value, 'Duplicate JSON field')
        value[name] = item
    return value


def encoded(value):
    return json.dumps(value, sort_keys=True, separators=(',', ':'), ensure_ascii=False, allow_nan=False).encode()


def sha(data):
    return hashlib.sha256(data).hexdigest()


def identifier(value):
    return isinstance(value, str) and re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9_.-]{0,127}', value)


def image_reference(pin):
    require(isinstance(pin, dict) and set(pin) == {'uri', 'sha256', 'bytes'}
            and isinstance(pin['sha256'], str) and re.fullmatch('[0-9a-f]{64}', pin['sha256'])
            and type(pin['bytes']) is int and 0 < pin['bytes'] <= LIMIT, 'Invalid OCI manifest pin')
    parsed = urlsplit(pin['uri'])
    require(parsed.scheme == 'oci' and parsed.netloc == parsed.hostname and not parsed.query and not parsed.fragment
            and (parsed.netloc in ('docker.io', 'ghcr.io') or ECR_HOST.fullmatch(parsed.netloc)
                 or re.fullmatch('[a-z0-9-]+-docker[.]pkg[.]dev', parsed.netloc))
            and re.fullmatch(r'/[A-Za-z0-9][A-Za-z0-9._/-]*@sha256:[0-9a-f]{64}', parsed.path)
            and all(part not in ('', '.', '..') for part in parsed.path[1:].split('/'))
            and pin['uri'].endswith('@sha256:' + pin['sha256']), 'Expected an immutable canonical OCI reference')
    return pin['uri'][6:]


def canonical_image(reference):
    name, digest = reference.rsplit('@sha256:', 1)
    if '/' not in name:
        name = 'docker.io/library/' + name
    elif '.' not in name.split('/')[0] and ':' not in name.split('/')[0]:
        name = 'docker.io/' + name
    return name + '@sha256:' + digest


def selection(root, track):
    require(isinstance(root, dict) and type(root.get('schema_version')) is int and root['schema_version'] == 1
            and set(root.get('tracks', {})) == {'general-release', 'early-release', 'developer-preview'},
            'Expected the versioned System track manifest')
    require(track in root['tracks'], 'Unknown release track')
    selected = root['tracks'][track]
    required = selected.get('targets', {}).get(TARGET, {}).get('components')
    require(isinstance(required, list) and 0 < len(required) <= 128
            and all(identifier(name) for name in required) and len(required) == len(set(required)),
            'Missing or invalid enrolled Kubernetes component set')
    for name in required:
        value = selected.get('components', {}).get(name, {})
        require(identifier(value.get('version')) and isinstance(value.get('source_commit'), str)
                and re.fullmatch('[0-9a-f]{40}', value['source_commit']), 'Invalid root component identity')
        image_reference(value.get('artifacts', {}).get(TARGET))
    return selected, required


def run(arguments):
    result = subprocess.run(arguments, capture_output=True)
    require(result.returncode == 0, 'OCI inspection failed; inspect operator diagnostics privately')
    return result.stdout


def verified_agent(package, source_commit):
    """The verified identity of the hosted Agent package copied out of its image.

    agent_package.verify also requires a Linux package's sandbox agent bundle
    (sandbox/agent.{tar.gz,json}) built from the same executable: the hosted owner
    delivers it into slim sandboxes from beside /opt/system-native/bin."""
    paths = list(package.rglob('*'))
    require(package.is_dir() and not package.is_symlink() and len(paths) <= 8192
            and all(not path.is_symlink() and (path.is_file() or path.is_dir()) for path in paths)
            and sum(path.stat().st_size for path in paths if path.is_file()) <= 2 * 1024**3,
            'Agent package exceeds bounds or contains unsafe files')
    manifest = agent_package.verify(package)
    require(manifest['source']['gitCommit'] == source_commit and manifest['source']['dirty'] is False
            and manifest['platform']['os'] == 'Linux' and manifest['platform']['architecture'] == 'x86_64',
            'Agent package source or platform differs from selected image')
    execution = manifest['build']['execution']
    require(execution['profile'] == 'studio' and execution.get('sandboxBackend') == 'openshell',
            'Kubernetes Agent requires the studio profile and OpenShell backend')
    require('sandbox/agent.tar.gz' in manifest['files'] and 'sandbox/agent.json' in manifest['files'],
            'Kubernetes Agent image lacks the sandbox agent its owner delivers')
    revision = manifest['application']['revision']
    require(re.fullmatch('source:[0-9a-f]{64}', revision), 'Invalid verified Agent application revision')
    deployment = manifest['artifacts']['nativeDeploymentId']
    require(re.fullmatch('build:[0-9a-f]{32}', deployment), 'Invalid verified Agent deployment identity')
    return dict(application_revision=revision, native_deployment_id=deployment)


class DockerImages:
    """Read immutable images and remove only this inspection's stopped containers."""
    def __init__(self, runner=run):
        self.run = runner
        self.containers = []

    def __enter__(self):
        return self

    def __exit__(self, kind, error, traceback):
        failures = []
        for container in self.containers:
            try:
                self.run(['docker', 'rm', '--volumes', container])
            except (ValueError, OSError):
                failures.append(container)
        require(not failures, 'Could not remove owned stopped inspection containers')

    def manifest(self, reference, digest, size):
        data = self.run(['docker', 'buildx', 'imagetools', 'inspect', reference, '--raw'])
        # Docker CLI versions may append a display newline to otherwise exact bytes.
        if len(data) == size + 1 and data.endswith(b'\n'):
            data = data[:-1]
        require(len(data) == size and sha(data) == digest, 'OCI manifest checksum or byte length differs from root pin')
        value = json.loads(data, object_pairs_hook=unique)
        require(value.get('schemaVersion') == 2, 'Unsupported OCI manifest schema')
        return value

    def resolve(self, pin):
        """Verify an immutable root and its unique Linux AMD64 manifest without pulling."""
        reference = image_reference(pin)
        value = self.manifest(reference, pin['sha256'], pin['bytes'])
        local_reference = reference
        if 'manifests' in value:
            candidates = [item for item in value['manifests'] if item.get('platform', {}).get('os') == 'linux'
                          and item.get('platform', {}).get('architecture') == 'amd64']
            require(len(candidates) == 1, 'OCI index must identify one Linux AMD64 image')
            child = candidates[0]
            require(isinstance(child.get('digest'), str) and re.fullmatch('sha256:[0-9a-f]{64}', child['digest'])
                    and type(child.get('size')) is int and 0 < child['size'] <= LIMIT, 'Invalid OCI platform manifest')
            local_reference = reference.split('@')[0] + '@' + child['digest']
            value = self.manifest(local_reference, child['digest'][7:], child['size'])
        config = value.get('config', {}).get('digest')
        require(isinstance(config, str) and re.fullmatch('sha256:[0-9a-f]{64}', config), 'OCI config identity missing')
        return local_reference, value

    def inspect(self, pin):
        local_reference, value = self.resolve(pin)
        config = value['config']['digest']
        observed = json.loads(self.run(['docker', 'image', 'inspect', local_reference]), object_pairs_hook=unique)
        require(isinstance(observed, list) and len(observed) == 1, 'Expected one locally available pinned image')
        image = observed[0]
        require(image.get('Id') == config and image.get('Os') == 'linux' and image.get('Architecture') == 'amd64'
                and canonical_image(local_reference) in [canonical_image(item) for item in image.get('RepoDigests', [])],
                'Local image config, platform or repository digest differs')
        return image

    def agent(self, image, source_commit):
        container = 'system-k8-inspect-' + uuid.uuid4().hex
        self.containers.append(container)
        self.run(['docker', 'create', '--name', container, '--network', 'none', '--read-only',
                  '--entrypoint', '/bin/true', image['Id']])
        with tempfile.TemporaryDirectory(prefix='system-k8-agent-') as temporary:
            package = Path(temporary) / 'package'
            self.run(['docker', 'cp', container + ':/opt/system-native', str(package)])
            return verified_agent(package, source_commit)


MANIFEST_TYPES = ', '.join(('application/vnd.oci.image.index.v1+json', 'application/vnd.oci.image.manifest.v1+json',
                            'application/vnd.docker.distribution.manifest.list.v2+json',
                            'application/vnd.docker.distribution.manifest.v2+json'))
LAYER_LIMIT = 2 * 1024**3
AGENT_ROOT = 'opt/system-native'


def gcloud_token():
    result = subprocess.run(['gcloud', 'auth', 'print-access-token'], capture_output=True, text=True)
    require(result.returncode == 0 and result.stdout.strip(), 'Artifact Registry token is unavailable')
    return result.stdout.strip()


def ecr_token(host):
    account, region = ECR_HOST.fullmatch(host).groups()
    result = subprocess.run(['aws', 'ecr', 'get-authorization-token', '--region', region,
                             '--registry-ids', account, '--output', 'json'], capture_output=True, text=True)
    require(result.returncode == 0, 'ECR authorization is unavailable')
    for entry in json.loads(result.stdout).get('authorizationData', []):
        if entry.get('proxyEndpoint') == 'https://' + host:
            return entry.get('authorizationToken')
    raise ValueError('ECR authorization does not match the pinned registry')


class RegistryImages(DockerImages):
    """Read pinned images straight from their registries: no Docker daemon, pull or container.

    ECR and Artifact Registry use the operator's cloud identity. Docker Hub and GHCR use
    anonymous pull tokens. Every manifest, config and layer is checked against its digest."""
    def __init__(self, opener=None, artifact_token=gcloud_token):
        super().__init__(runner=None)
        self.opener = opener or urllib.request.build_opener(urllib.request.ProxyHandler({}))
        self.artifact_token = artifact_token
        self.tokens = {}
        self.layers = {}

    def __exit__(self, kind, error, traceback):
        return None

    def location(self, reference):
        name, digest = canonical_image(reference).rsplit('@', 1)
        host, path = name.split('/', 1)
        # During a registry move, sibling components still name their old
        # immutable locations. Read the same bytes from the operator's mirror.
        # The output and all manifest, config and layer digest checks stay bound
        # to the signed input. Never use a mirror for unrelated public images.
        mirror = os.environ.get('SYSTEM_RELEASE_ECR_MIRROR')
        if mirror and host.endswith('-docker.pkg.dev'):
            registry, _, prefix = mirror.partition('/')
            component = path.rsplit('/', 1)[-1]
            require(ECR_HOST.fullmatch(registry) and re.fullmatch(r'[a-z0-9]+(?:[._/-][a-z0-9]+)*', prefix)
                    and component in ('agent', 'studio', 'sandbox-preview', 'zitadel'),
                    'Invalid ECR mirror or unenrolled component')
            return registry, prefix + '/' + component, digest
        return ('registry-1.docker.io' if host == 'docker.io' else host), path, digest

    def token(self, host, path):
        if (host, path) not in self.tokens:
            if ECR_HOST.fullmatch(host):
                value = ecr_token(host)
            elif host.endswith('-docker.pkg.dev'):
                value = self.artifact_token()
            else:
                realm = {'registry-1.docker.io': 'https://auth.docker.io/token?service=registry.docker.io',
                         'ghcr.io': 'https://ghcr.io/token?service=ghcr.io'}[host]
                with self.opener.open(realm + '&scope=repository:' + path + ':pull', timeout=60) as response:
                    body = json.loads(response.read(65536))
                value = body.get('token') or body.get('access_token')
            require(isinstance(value, str) and value, 'Registry pull token is unavailable')
            self.tokens[(host, path)] = value
        return self.tokens[(host, path)]

    def fetch(self, reference, kind, digest, limit, accept=None):
        host, path, _ = self.location(reference)
        request = urllib.request.Request(f'https://{host}/v2/{path}/{kind}/{digest}')
        # Registry blobs may redirect to signed storage URLs. Never forward registry credentials.
        scheme = 'Basic ' if ECR_HOST.fullmatch(host) else 'Bearer '
        request.add_unredirected_header('Authorization', scheme + self.token(host, path))
        if accept:
            request.add_header('Accept', accept)
        try:
            with self.opener.open(request, timeout=600) as response:
                data = response.read(limit + 1)
        except OSError as error:
            raise ValueError('Registry read failed for ' + kind + ' ' + digest[:19]) from error
        require(len(data) <= limit and 'sha256:' + sha(data) == digest, 'Registry object differs from its digest')
        return data

    def manifest(self, reference, digest, size):
        data = self.fetch(reference, 'manifests', 'sha256:' + digest, LIMIT, MANIFEST_TYPES)
        require(len(data) == size, 'OCI manifest checksum or byte length differs from root pin')
        value = json.loads(data, object_pairs_hook=unique)
        require(value.get('schemaVersion') == 2, 'Unsupported OCI manifest schema')
        return value

    def inspect(self, pin):
        local_reference, value = self.resolve(pin)
        config_digest = value['config']['digest']
        config = json.loads(self.fetch(local_reference, 'blobs', config_digest, LIMIT), object_pairs_hook=unique)
        require(config.get('os') == 'linux' and config.get('architecture') == 'amd64', 'Pinned image platform differs')
        layers = value.get('layers')
        require(isinstance(layers, list) and len(layers) <= 256
                and all(isinstance(row.get('digest'), str) and re.fullmatch('sha256:[0-9a-f]{64}', row['digest'])
                        for row in layers), 'Invalid OCI layer list')
        self.layers[local_reference] = [row['digest'] for row in layers]
        return dict(Id=config_digest, Os=config['os'], Architecture=config['architecture'],
                    RepoDigests=[local_reference], Config=dict(Labels=(config.get('config') or {}).get('Labels') or {}))

    def agent(self, image, source_commit):
        reference = image['RepoDigests'][0]
        layers = self.layers[reference]
        with tempfile.TemporaryDirectory(prefix='system-k8-agent-') as temporary:
            package = Path(temporary) / 'package'
            for digest in layers:
                apply_layer(self.fetch(reference, 'blobs', digest, LAYER_LIMIT), package)
            require(package.is_dir(), 'Agent image lacks /opt/system-native')
            return verified_agent(package, source_commit)


def remove(path):
    if path.is_dir() and not path.is_symlink():
        shutil.rmtree(path)
    elif path.exists() or path.is_symlink():
        path.unlink()


def apply_layer(data, package):
    """Apply one image layer's /opt/system-native entries (OCI whiteouts included) to PACKAGE."""
    with tarfile.open(fileobj=io.BytesIO(data), mode='r:*') as layer:
        for member in layer.getmembers():
            path = PurePosixPath(member.name.lstrip('./').lstrip('/'))
            if path.parts[:2] != tuple(AGENT_ROOT.split('/')) and PurePosixPath(AGENT_ROOT) not in path.parents:
                if ((path.name == '.wh..wh..opq' and path.parent in PurePosixPath(AGENT_ROOT).parents)
                        or path == PurePosixPath('opt/.wh.system-native')):
                    remove(package)
                continue
            relative = PurePosixPath(*path.parts[2:])
            require('..' not in relative.parts, 'Unsafe image path')
            if relative.name == '.wh..wh..opq':
                directory = package / relative.parent
                if directory.is_dir():
                    for child in directory.iterdir():
                        remove(child)
                continue
            if relative.name.startswith('.wh.'):
                remove(package / relative.parent / relative.name[4:])
                continue
            target = package / relative if relative.parts else package
            if member.isdir():
                target.mkdir(parents=True, exist_ok=True)
            elif member.isfile():
                target.parent.mkdir(parents=True, exist_ok=True)
                remove(target)
                with layer.extractfile(member) as stream, target.open('wb') as output:
                    shutil.copyfileobj(stream, output)
                target.chmod(0o755 if member.mode & 0o111 else 0o644)
            else:
                raise ValueError('Agent package contains unsafe files')


def generate(root, track, images):
    selected, required = selection(root, track)
    verified = {}
    for name in required:
        component = selected['components'][name]
        pin = component['artifacts'][TARGET]
        revision = component.get('target_revisions', {}).get(TARGET, component)
        image = images.inspect(pin)
        # These two labels identify System code. Dependency labels may identify
        # packaging recipes instead of the upstream commit selected by the root.
        if name in ('agent', 'studio'):
            labels = image.get('Config', {}).get('Labels') or {}
            require(labels.get('org.opencontainers.image.revision') == revision['source_commit'],
                    'System application image source differs from root')
        verified[name] = image
    components = {}
    for name in required:
        component = selected['components'][name]
        revision = component.get('target_revisions', {}).get(TARGET, component)
        row = dict(version=revision['version'], source_commit=revision['source_commit'],
                   image=image_reference(component['artifacts'][TARGET]))
        if name == 'agent':
            row.update(images.agent(verified[name], revision['source_commit']))
        components[name] = row
    result = dict(schema_version=1, platform='linux-x86_64', components=components)
    require(len(encoded(result)) <= LIMIT, 'Generated target metadata exceeds limit')
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--manifest', type=Path, required=True)
    parser.add_argument('--track', choices=('general-release','early-release','developer-preview'), default='developer-preview')
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--reader', choices=('docker', 'registry'), default='docker',
                        help='registry reads pinned images over HTTPS with no Docker daemon')
    args = parser.parse_args()
    require(args.manifest.is_file() and not args.manifest.is_symlink() and args.manifest.stat().st_size <= LIMIT,
            'Root manifest must be a bounded regular file')
    root = track_catalog.resolve(json.loads(args.manifest.read_bytes(), object_pairs_hook=unique))
    require(not args.output.exists() and not args.output.is_symlink(), 'Refusing to overwrite target metadata')
    with (RegistryImages() if args.reader == 'registry' else DockerImages()) as images:
        result = generate(root, args.track, images)
    data = encoded(result)
    with args.output.open('xb') as output:
        output.write(data)
    print(json.dumps(dict(target=TARGET, sha256=sha(data), bytes=len(data), built=False, published=False)))


if __name__ == '__main__': main()
