#!/usr/bin/env python3
"""Build, push and record System release images on an isolated Docker daemon.

Produces images only. It never signs, changes a release track or promotes;
Releases consumes the recorded digests through its own reviewed process.
"""
import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import sys

ROOT = Path(__file__).resolve().parents[1]
RUST_IMAGE = 'rust:1.98.1-bookworm@sha256:93ce27a88655056a51dbdd8f5f2d7ddc071c7b0070fb288a37b5a285fc83971e'
WEB_IMAGE = 'node:24.13.1-bookworm-slim@sha256:a81a03dd965b4052269a57fac857004022b522a4bf06e7a739e25e18bce45af2'
DISTROLESS_IMAGE = 'gcr.io/distroless/cc-debian12@sha256:9dac0a79194e45a7da0158a9c6da57b217585af0786db3845d1f0ec1a0dd182f'
RUST_SERVICE_ARGS = ['--build-arg=BUILD_IMAGE=' + RUST_IMAGE, '--build-arg=RUNTIME_IMAGE=' + DISTROLESS_IMAGE]
SETS = {
    'tenant': ['studio', 'sandbox-access', 'sandbox-preview'],
    'native': ['agent', 'thread-minion', 'team-workspace'],
    'model-broker': ['model-broker'],
}
SDK_REPOSITORY = 'https://github.com/gethamster/oss-adam.git'
# `system snapshot build` names a template from a project; the release image is the
# same for every installation, which binds it to its own System project.
SNAPSHOT_PROJECT = '00000000-0000-4000-8000-000000000000'
REVISION_LABEL = 'org.opencontainers.image.revision'
LIMIT = 2 * 1024**2


def require(condition, message):
    if not condition:
        raise ValueError(message)


def run(arguments, **options):
    return subprocess.run(arguments, check=True, **options)


def output(arguments, **options):
    return run(arguments, capture_output=True, **options).stdout


def images(commit, models):
    """The release image recipes, unchanged from the retired Cloud Build configs."""
    native = [f'--build-arg=SYSTEM_SOURCE_COMMIT={commit}']
    environment = ['--file=sandboxes/environments/Dockerfile', '--platform=linux/amd64', '--build-arg=SOURCE=bundles', *native,
                   f'--build-arg=MODEL_PROVIDER={models["environment_provider"]}',
                   f'--build-arg=MODEL_ID={models["environment_id"]}']
    return {
        'studio': ('platform-studio', 'repository', ['--file=apps/studio/Dockerfile']),
        'sandbox-access': ('sandbox-access', 'repository', ['--file=packages/sandbox-access/Dockerfile', *RUST_SERVICE_ARGS]),
        'sandbox-preview': ('sandbox-preview', 'repository', ['--file=packages/sandbox-preview/Dockerfile', '--build-arg=WEB_BUILD_IMAGE=' + WEB_IMAGE, *RUST_SERVICE_ARGS]),
        'model-broker': ('model-broker', 'repository', ['--file=packages/model-broker/Dockerfile', *RUST_SERVICE_ARGS]),
        'agent': ('native-agent', 'bundles', ['--target=runtime', *native, '--build-arg=EXECUTION_PROFILE=studio',
                                             '--build-arg=SANDBOX_BACKEND=openshell',
                                             f'--build-arg=MODEL_PROVIDER={models["provider"]}',
                                             f'--build-arg=MODEL_ID={models["id"]}']),
        'thread-minion': ('thread-minion', 'bundles', ['--target=thread-minion', *environment]),
        'team-workspace': ('team-workspace', 'bundles', ['--target=team-workspace', *environment]),
    }


def changed_images(paths):
    common = {'LICENSE', '.dockerignore', 'scripts/release-images.py'}
    studio = json.loads((ROOT / '.dagger/studio.json').read_text())['source_paths']
    agent = json.loads((ROOT / '.dagger/agent.json').read_text())['source_paths']
    environment = ('sandboxes/environments', 'apps/agent', 'packages/identity',
                   'apps/studio/server/examples/thread-minion')
    inputs = {
        'studio': studio,
        'agent': agent,
        'sandbox-access': ('packages/identity', 'packages/provider-library', 'packages/sandbox-access',
                           'packages/sandbox-credential-relay', 'apps/agent/extensions/sandbox-network-profile',
                           'apps/agent/extensions/sandbox-placement-policy'),
        'sandbox-preview': ('apps/studio/web', 'packages/identity', 'packages/sandbox-access/proto',
                            'packages/sandbox-preview'),
        'model-broker': ('packages/model-broker', 'apps/agent/extensions/model-federation'),
        'thread-minion': environment,
        'team-workspace': environment,
    }
    return {name for name, roots in inputs.items() if any(
        path in common or any(path == root or path.startswith(root + '/') for root in roots)
        for path in paths
    )}


def plan(args):
    commit = args.source_commit
    require(re.fullmatch('[0-9a-f]{40}', commit), 'Source commit must be a full lowercase SHA-1')
    require(output(['git', '-C', str(ROOT), 'rev-parse', 'HEAD'], text=True).strip() == commit,
            'Checkout differs from the requested source commit')
    require(not output(['git', '-C', str(ROOT), 'status', '--porcelain'], text=True).strip(), 'Checkout is not clean')
    ancestry = subprocess.run(['git', '-C', str(ROOT), 'merge-base', '--is-ancestor', commit, 'origin/main'])
    require(ancestry.returncode == 0, 'Release images are built only from commits on main')
    require(re.fullmatch(r'[a-z0-9-]+-docker\.pkg\.dev/[a-z][a-z0-9-]{4,28}[a-z0-9]/[a-z0-9][a-z0-9._-]*', args.registry),
            'Registry must be an Artifact Registry Docker repository')
    tag = args.tag or commit
    require(re.fullmatch(r'[A-Za-z0-9_][A-Za-z0-9_.-]{0,127}', tag), 'Invalid image tag')
    models = dict(provider=args.model_provider, id=args.model_id,
                  environment_provider=args.environment_model_provider, environment_id=args.environment_model_id)
    for value in models.values():
        require(re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9._-]{0,127}', value), 'Invalid model profile value')
    selected = [key for name in (SETS if args.set == 'all' else [args.set]) for key in SETS[name]]
    if args.changed_since and set(args.changed_since) != {'0'}:
        require(re.fullmatch('[0-9a-f]{40}', args.changed_since), 'Base commit must be a full lowercase SHA-1')
        paths = output(['git', '-C', str(ROOT), 'diff', '--name-only', '-z', args.changed_since, commit], text=True).split('\0')
        changed = changed_images(paths)
        selected = [key for key in selected if key in changed]
    recipes = images(commit, models)
    matrix = [dict(key=key, image=recipes[key][0], context=recipes[key][1], reference=f'{args.registry}/{recipes[key][0]}:{tag}',
                   arguments=recipes[key][2]) for key in selected]
    print(json.dumps(dict(include=matrix), separators=(',', ':')))


def locked_sdk():
    lock = (ROOT / 'apps/agent/Cargo.lock').read_text()
    revisions = set(re.findall(r'source = "git\+https://github\.com/gethamster/adam\.git\?rev=([0-9a-f]{40})#\1"', lock))
    require(len(revisions) == 1, 'Adam SDK must be exactly pinned to one revision')
    return revisions.pop()


def bundle_context(directory):
    """Assemble the verified-bundle context: two Git bundles plus the tracked recipes."""
    token = os.environ.pop('SDK_READ_TOKEN', '')
    require(token, 'Read-only Adam SDK token required')
    sdk = directory / 'sdk.git'
    header = 'AUTHORIZATION: basic ' + base64.b64encode(('x-access-token:' + token).encode()).decode()
    environment = dict(os.environ, GIT_TERMINAL_PROMPT='0', GIT_CONFIG_COUNT='1',
                       GIT_CONFIG_KEY_0='http.https://github.com/.extraheader', GIT_CONFIG_VALUE_0=header)
    run(['git', 'clone', '--quiet', '--bare', SDK_REPOSITORY, str(sdk)], env=environment)
    revision = locked_sdk()
    require(output(['git', '-C', str(sdk), 'rev-parse', '--verify', revision + '^{commit}'], text=True).strip() == revision,
            'Locked Adam SDK revision is missing from its repository')
    context = directory / 'context'
    (context / 'sandboxes/environments').mkdir(parents=True)
    run(['git', '-C', str(ROOT), 'bundle', 'create', '--quiet', str(context / 'system.bundle'), 'HEAD'])
    run(['git', '-C', str(sdk), 'bundle', 'create', '--quiet', str(context / 'sdk.bundle'), '--all'])
    shutil.copyfile(ROOT / 'discovery/containers/native-package/Dockerfile', context / 'Dockerfile')
    for name in ('Dockerfile', 'Dockerfile.dockerignore'):
        shutil.copyfile(ROOT / 'sandboxes/environments' / name, context / 'sandboxes/environments' / name)
    shutil.rmtree(sdk)
    return context


def tracked_context(directory, commit):
    context = directory / 'context'
    context.mkdir()
    archive = directory / 'source.tar'
    run(['git', '-C', str(ROOT), 'archive', '--output', str(archive), commit])
    run(['tar', '-xf', str(archive), '-C', str(context)])
    archive.unlink()
    return context


def repository_of(reference):
    return reference.rsplit(':', 1)[0]


def record(reference, commit):
    """Verify the pushed image and describe its registry manifest exactly."""
    image = json.loads(output(['docker', 'image', 'inspect', reference]))[0]
    require(image['Config']['Labels'].get(REVISION_LABEL) == commit, 'Pushed image lacks its source revision label')
    require(image.get('Os') == 'linux' and image.get('Architecture') == 'amd64', 'Release images must be Linux AMD64')
    repository = repository_of(reference)
    digests = [item.split('@', 1)[1] for item in image.get('RepoDigests', []) if item.split('@', 1)[0] == repository]
    require(len(digests) == 1 and re.fullmatch('sha256:[0-9a-f]{64}', digests[0]), 'Registry digest missing after push')
    pinned = repository + '@' + digests[0]
    data = output(['docker', 'buildx', 'imagetools', 'inspect', pinned, '--raw'])
    # Docker CLI versions may append a display newline to otherwise exact bytes.
    if hashlib.sha256(data).hexdigest() != digests[0][7:] and data.endswith(b'\n'):
        data = data[:-1]
    digest = hashlib.sha256(data).hexdigest()
    require(digest == digests[0][7:] and 0 < len(data) <= LIMIT, 'Registry manifest differs from pushed digest')
    project = os.environ.get('SYSTEM_PROJECT_ID', '')
    uri = 'oci://' + pinned
    if project:
        uri = uri.replace(f'-docker.pkg.dev/{project}/', '-docker.pkg.dev/${SYSTEM_PROJECT_ID}/', 1)
    return dict(reference=pinned, tag=reference, artifact=dict(uri=uri, sha256=digest, bytes=len(data)))


def upload_r2(publisher, directory, key, commit, reference):
    archive = directory / (key + '.docker.tar.gz')
    with archive.open('xb') as compressed, subprocess.Popen(
        ['docker', 'save', reference], stdout=subprocess.PIPE
    ) as save:
        with save.stdout:
            run(['gzip', '-n', '-c'], stdin=save.stdout, stdout=compressed)
        require(save.wait() == 0, 'Docker could not export the release image')
    receipt = json.loads(output([sys.executable, str(publisher), '--component', key,
                                '--target', 'linux-x86_64', '--source-commit', commit,
                                '--artifact', str(archive)], text=True))
    print(json.dumps(receipt, sort_keys=True), flush=True)
    return receipt


def build(args):
    entry = json.loads(args.entry)
    commit = args.source_commit
    require(output(['git', '-C', str(ROOT), 'rev-parse', 'HEAD'], text=True).strip() == commit,
            'Checkout differs from the requested source commit')
    reference = entry['reference']
    with tempfile.TemporaryDirectory(prefix='release-image-', dir=os.environ.get('RUNNER_TEMP')) as temporary:
        directory = Path(temporary)
        context = bundle_context(directory) if entry['context'] == 'bundles' else tracked_context(directory, commit)
        run(['docker', 'build', '--provenance=false', '--sbom=false', '--platform=linux/amd64',
             *entry['arguments'], f'--label={REVISION_LABEL}={commit}', f'--tag={reference}', '.'],
            cwd=context, env=dict(os.environ, DOCKER_BUILDKIT='1'))
        receipt = upload_r2(args.r2_publisher, Path(temporary), entry['key'], commit, reference)
    # Keep the registry image for the existing Kubernetes consumer after the R2 upload.
    run(['docker', 'push', '--quiet', reference])
    result = dict(key=entry['key'], image=entry['image'], source_commit=commit, r2=receipt, **record(reference, commit))
    Path(args.output).write_text(json.dumps(result, indent=2, sort_keys=True) + '\n')
    print(json.dumps(result, sort_keys=True))


def snapshot(args):
    """Build System's project snapshot on a pushed thread image, then push and record it.

    `system snapshot build` builds and verifies it (layers extend the base, runtime
    unchanged). The image holds no project identity: sandbox access binds it to an
    installation's System project in `project_placements`.
    """
    commit = args.source_commit
    require(output(['git', '-C', str(ROOT), 'rev-parse', 'HEAD'], text=True).strip() == commit,
            'Checkout differs from the requested source commit')
    require(re.fullmatch(r'[^@\s]+/thread-minion@sha256:[0-9a-f]{64}', args.base), 'Base must be a pinned thread-minion image')
    reference = f'{repository_of(args.base).rsplit("/", 1)[0]}/system-snapshot:{args.tag or commit}'
    exists = subprocess.run(['docker', 'buildx', 'imagetools', 'inspect', reference], capture_output=True)
    require(exists.returncode != 0, 'Image tag already exists in the immutable repository; select a new tag')
    require(os.environ.get('GITHUB_TOKEN'), 'GitHub token for the private Adam dependency required')
    run(['docker', 'pull', '--quiet', args.base])
    with tempfile.TemporaryDirectory(prefix='release-snapshot-', dir=os.environ.get('RUNNER_TEMP')) as temporary:
        registry = Path(temporary) / 'snapshots.json'
        repository = Path(temporary) / 'source'
        run(['git', 'clone', '--quiet', '--shared', '--no-checkout', str(ROOT), str(repository)])
        run(['git', '-C', str(repository), 'checkout', '--quiet', '--detach', commit])
        # ponytail: the builder needs a project only to name a template; the image is project-free.
        run([args.system, 'snapshot', 'build', '--project', SNAPSHOT_PROJECT, '--repo', str(repository),
             '--base', args.base, '--registry', str(registry)])
        entry = json.loads(registry.read_text())['snapshots'][0]
    # BuildKit cannot start FROM a bare image ID, so use the builder's local tag after
    # checking that it still names the verified image.
    local = f'system-snapshot:{entry["template"]}'
    require(json.loads(output(['docker', 'image', 'inspect', local]))[0]['Id'] == entry['image'],
            'Local snapshot tag differs from the built snapshot')
    # The release label goes on a config-only build: no layer changes, so the verified
    # layers are exactly what is pushed.
    run(['docker', 'build', '--provenance=false', '--sbom=false',
         f'--label={REVISION_LABEL}={commit}', f'--tag={reference}', '-'],
        input=f'FROM {local}\n'.encode(), env=dict(os.environ, DOCKER_BUILDKIT='1'))
    with tempfile.TemporaryDirectory(prefix='snapshot-r2-', dir=os.environ.get('RUNNER_TEMP')) as temporary:
        receipt = upload_r2(args.r2_publisher, Path(temporary), 'system-snapshot', commit, reference)
    run(['docker', 'push', '--quiet', reference])
    result = dict(key='system-snapshot', image='system-snapshot', source_commit=commit, base=args.base, r2=receipt,
                  **record(reference, commit))
    Path(args.output).write_text(json.dumps(result, indent=2, sort_keys=True) + '\n')
    print(json.dumps(result, separators=(',', ':'), sort_keys=True))


def collect(args):
    expected = [item['key'] for item in json.loads(args.matrix)['include']]
    fragments = [json.loads(path.read_text()) for path in sorted(Path(args.fragments).rglob('*.json'))]
    found = {item['key']: item for item in fragments}
    require(len(found) == len(fragments) and sorted(found) == sorted(expected), 'Image results differ from the build plan')
    commits = {item['source_commit'] for item in fragments}
    require(len(commits) == 1, 'Image results name different source commits')
    result = dict(schema_version=1, source_commit=commits.pop(), images=found)
    Path(args.output).write_text(json.dumps(result, indent=2, sort_keys=True) + '\n')
    if os.environ.get('GITHUB_STEP_SUMMARY'):
        rows = [f'| {key} | `{item["reference"]}` | {item["artifact"]["bytes"]} |' for key, item in sorted(found.items())]
        with open(os.environ['GITHUB_STEP_SUMMARY'], 'a') as summary:
            summary.write('\n'.join(['| Image | Digest reference | Manifest bytes |', '| --- | --- | --- |', *rows]) + '\n')
    print(json.dumps(result, separators=(',', ':'), sort_keys=True))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest='command', required=True)
    planned = commands.add_parser('plan')
    planned.add_argument('--set', choices=['all', *SETS], required=True)
    planned.add_argument('--source-commit', required=True)
    planned.add_argument('--registry', required=True)
    planned.add_argument('--tag', default='')
    planned.add_argument('--changed-since')
    planned.add_argument('--model-provider', required=True)
    planned.add_argument('--model-id', required=True)
    planned.add_argument('--environment-model-provider', required=True)
    planned.add_argument('--environment-model-id', required=True)
    built = commands.add_parser('build')
    built.add_argument('--entry', required=True)
    built.add_argument('--source-commit', required=True)
    built.add_argument('--output', required=True)
    built.add_argument('--r2-publisher', required=True, type=Path)
    snapshotted = commands.add_parser('snapshot')
    snapshotted.add_argument('--base', required=True)
    snapshotted.add_argument('--r2-publisher', required=True, type=Path)
    snapshotted.add_argument('--system', required=True)
    snapshotted.add_argument('--source-commit', required=True)
    snapshotted.add_argument('--tag', default='')
    snapshotted.add_argument('--output', required=True)
    collected = commands.add_parser('collect')
    collected.add_argument('--matrix', required=True)
    collected.add_argument('--fragments', required=True)
    collected.add_argument('--output', required=True)
    args = parser.parse_args()
    {'plan': plan, 'build': build, 'snapshot': snapshot, 'collect': collect}[args.command](args)


if __name__ == '__main__':
    main()
