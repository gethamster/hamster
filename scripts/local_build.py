#!/usr/bin/env python3
"""Explicit native artifact production. Installation and promotion never call this."""
import argparse
import fcntl
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tarfile
import tempfile
import time
from urllib.error import HTTPError
from urllib.request import Request, urlopen

COMPONENTS = ('discover', 'discover-runs', 'deliver', 'deliver-bridge', 'release', 'signals', 'walgit')

def validate_registry(value):
    if not re.fullmatch(r'(?:localhost|127\.0\.0\.1):[1-9][0-9]{0,4}', value):
        raise ValueError('local publisher requires an explicit loopback registry')
    if int(value.rsplit(':', 1)[1]) > 65535:
        raise ValueError('invalid registry port')
    return value


def validate_relative(value):
    path = Path(value)
    if path.is_absolute() or '..' in path.parts or not path.parts:
        raise ValueError('recipe must be a relative committed path')
    return str(path)


def archive_source(repo, revision, destination):
    if not re.fullmatch(r'[0-9a-f]{40}|[0-9a-f]{64}', revision):
        raise ValueError('a full source commit is required')
    def git(*args):
        return subprocess.check_output(['git', '-C', str(repo), *args]).decode().strip()
    tree = git('rev-parse', revision+'^{tree}')
    epoch = int(git('show', '-s', '--format=%ct', revision))
    with tempfile.TemporaryFile() as stream:
        subprocess.run(['git', '-C', str(repo), 'archive', revision], stdout=stream, check=True)
        stream.seek(0)
        with tarfile.open(fileobj=stream) as archive:
            for member in archive.getmembers():
                validate_relative(member.name)
                if not (member.isfile() or member.isdir()):
                    raise ValueError('source archive contains links or special files')
                archive.extract(member, destination)
    return tree, epoch


def recipe_identity(recipe, target, build_args, component=None):
    payload = {'recipe': recipe, 'target': target, 'build_args': build_args,
               'platform': 'linux/arm64'}
    if component is not None:
        if component not in COMPONENTS:
            raise ValueError('component is not allowlisted')
        payload['component'] = component
    return hashlib.sha256(json.dumps(payload, sort_keys=True, separators=(',', ':')).encode()).hexdigest()


def verify_identity(image, commit, tree, recipe_hash=None, component=None):
    labels = image.get('Config', {}).get('Labels') or {}
    # Registry config documents use lowercase keys; Docker inspect uses uppercase.
    if not labels:
        labels = image.get('config', {}).get('Labels') or {}
    if (image.get('Architecture', image.get('architecture')) != 'arm64'
            or image.get('Os', image.get('os')) != 'linux'
            or labels.get('org.opencontainers.image.revision') != commit
            or labels.get('sh.horde.tree') != tree
            or (recipe_hash is not None and labels.get('sh.horde.recipe') != recipe_hash)
            or (component is not None and labels.get('sh.horde.component') != component)):
        raise ValueError('existing artifact source, tree, or platform mismatch')


def build_command(tag, recipe, target, commit, tree, epoch, build_args, component=None):
    result = ['docker', 'buildx', 'build', '--platform', 'linux/arm64', '--load',
              '--progress', 'plain', '--file', recipe, '--tag', tag,
              '--label', 'org.opencontainers.image.revision='+commit,
              '--label', 'sh.horde.tree='+tree,
              '--label', 'sh.horde.recipe='+recipe_identity(recipe, target, build_args, component),
              '--build-arg', 'SOURCE_DATE_EPOCH='+str(epoch)]
    if component is not None:
        result += ['--label', 'sh.horde.component='+component]
    if target:
        result += ['--target', target]
    for key, value in sorted(build_args.items()):
        if not re.fullmatch(r'[A-Z][A-Z0-9_]*', key):
            raise ValueError('invalid build argument name')
        result += ['--build-arg', key+'='+value]
    return result + ['.']


def registry_get(registry, path, manifest=False):
    headers = {'Accept': ', '.join(['application/vnd.oci.image.manifest.v1+json',
                                  'application/vnd.docker.distribution.manifest.v2+json'])} if manifest else {}
    with urlopen(Request('http://'+registry+'/v2/'+path, headers=headers), timeout=15) as response:
        body = response.read(4 * 1024 * 1024 + 1)
        if len(body) > 4 * 1024 * 1024:
            raise ValueError('registry metadata exceeds limit')
        return json.loads(body), 'sha256:'+hashlib.sha256(body).hexdigest()


def inspect_tag(registry, name, tag):
    try:
        manifest, digest = registry_get(registry, name+'/manifests/'+tag, True)
    except HTTPError as error:
        if error.code == 404:
            return None
        raise
    config_digest = manifest['config']['digest']
    if not re.fullmatch(r'sha256:[0-9a-f]{64}', config_digest):
        raise ValueError('invalid registry image configuration')
    config, actual = registry_get(registry, name+'/blobs/'+config_digest)
    if actual != config_digest:
        raise ValueError('registry config digest mismatch')
    return config, digest


def save_receipt(path, receipt):
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, 'w') as stream:
        json.dump(receipt, stream, indent=2)
        stream.write('\n')


def admit_new_artifact(registry, state_dir=None):
    port = int(registry.rsplit(':', 1)[1])
    scopes = {17350: 'foundry', 17450: 'local'}
    if port not in scopes:
        raise ValueError('native publisher requires a scoped installation registry')
    scope = scopes[port]
    state = Path(state_dir) if state_dir else Path.home() / '.local/share/hamster-system' / scope
    spec = importlib.util.spec_from_file_location('local_stack', Path(__file__).with_name('local_stack.py'))
    stack = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(stack)
    decision = stack.artifact_admission(scope, state)
    if not decision['admitted']:
        raise ValueError('scoped registry publication paused at artifact admission threshold')


def publish(args):
    registry = validate_registry(args.registry)
    if not re.fullmatch(r'[a-z][a-z0-9/_-]{0,100}', args.name):
        raise ValueError('invalid scoped image name')
    recipe = validate_relative(args.dockerfile)
    output = Path(args.receipt).resolve()
    if output.exists():
        raise ValueError('receipt already exists; inspect it instead of overwriting')
    output.parent.mkdir(parents=True, exist_ok=True)
    build_args = dict(item.split('=', 1) for item in args.build_arg)
    component = getattr(args, 'component', None)
    recipe_hash = recipe_identity(recipe, args.target, build_args, component)
    started = time.monotonic()
    # A private serialized cache lease prevents concurrent incompatible builds.
    lock = output.parent / '.native-build.lock'
    fd = os.open(lock, os.O_RDWR | os.O_CREAT, 0o600)
    with os.fdopen(fd, 'w') as lease:
        fcntl.flock(lease, fcntl.LOCK_EX | fcntl.LOCK_NB)
        with tempfile.TemporaryDirectory(prefix='foundry-source-') as tmp:
            tree, epoch = archive_source(args.repo, args.revision, Path(tmp))
            if not (Path(tmp) / recipe).is_file():
                raise ValueError('recipe is not present at the source checkpoint')
            tag = 'git-'+args.revision+'-'+recipe_hash[:16]
            identity = inspect_tag(registry, args.name, tag)
            reused = identity is not None
            if identity:
                verify_identity(identity[0], args.revision, tree, recipe_hash, component)
            else:
                if shutil.disk_usage(tmp).free < args.min_free_gib * 2**30:
                    raise ValueError('disk pressure: build admission paused')
                admit_new_artifact(registry, getattr(args, 'state_dir', None))
                subprocess.run(build_command(registry+'/'+args.name+':'+tag, recipe, args.target,
                                             args.revision, tree, epoch, build_args, component), cwd=tmp, check=True)
                subprocess.run(['docker', 'push', registry+'/'+args.name+':'+tag], check=True)
                identity = inspect_tag(registry, args.name, tag)
                if identity is None:
                    raise ValueError('publication did not produce an artifact')
                verify_identity(identity[0], args.revision, tree, recipe_hash, component)
            receipt = {'schema_version': 1, 'built_commit': args.revision, 'tree_sha': tree,
                       'image': registry+'/'+args.name+'@'+identity[1], 'artifact_digest': identity[1],
                       'platform': 'linux/arm64', 'recipe_hash': recipe_hash, 'reused': reused,
                       'wall_seconds': round(time.monotonic()-started, 3)}
            if component is not None:
                receipt['component'] = component
            save_receipt(output, receipt)
            print(json.dumps(receipt))
            return receipt


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--repo', required=True)
    parser.add_argument('--revision', required=True)
    parser.add_argument('--registry', required=True)
    parser.add_argument('--name', required=True)
    parser.add_argument('--dockerfile', default='Dockerfile')
    parser.add_argument('--target')
    parser.add_argument('--component', choices=COMPONENTS)
    parser.add_argument('--build-arg', action='append', default=[])
    parser.add_argument('--receipt', required=True)
    parser.add_argument('--state-dir', type=Path,
                        help='private installation state for registry artifact admission')
    parser.add_argument('--min-free-gib', type=float, default=4)
    args = parser.parse_args()
    if args.min_free_gib < 4:
        parser.error('minimum free space cannot be less than 4 GiB')
    publish(args)


if __name__ == '__main__':
    main()
