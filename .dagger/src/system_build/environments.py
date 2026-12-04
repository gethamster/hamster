"""Share the environment Dockerfile build between the retained OCI images and their Kata guests.

The build retains `thread-minion` and `team-workspace` (the normal-runtime images)
plus the Kata guest layer of the `kata` source input (oss-openshell-kata's
`runtime/Dockerfile.layer`): its final stage as an ordered plan and the files that
stage copies. Four images would exceed the 2 GiB managed transfer allowance, so
publication applies that plan and publishes all four by digest.

Each image is retained as two archives: `<name>-base.oci.tar`, the Dockerfile's
`<name>-base` stage built without the System source (operating system, toolchains,
dependency tooling), and `<name>-system.oci.tar`, the few files a System commit
changes (the Dockerfile's `<name>-system` stage). The image is the base plus the Kata
layer's workspace helper, its Docker request wrappers, those files and the revision
label; its Kata guest is the base plus the Kata layer, those files and the revision
label. The check and publication build both the same way, so the Kata layer's package
installation runs on a base that a System commit does not change, and the engine can
reuse it from its cache.

Docker promotion: the normal runtime has no Docker daemon, so the image's
`/usr/local/bin/docker` and `docker-compose` reach the Kata source's request wrappers
(`runtime/docker-request`, what its `runtime/Dockerfile.standard-layer` installs, kept as
`/usr/libexec/openshell/<tool>-request`) through System's docker gate. The gate says when
the project turned Docker off in Settings > Delivery; otherwise the wrappers answer help
and version through the real CLI at `/usr/libexec/openshell/` and turn any other call into
a request the owner reads (apps/agent/src/sandbox_owner/delivery/docker_move.rs) to move the session
to its Kata guest. The Kata guest keeps the real CLI: a wrapper there would request the
move again.
"""
import asyncio
import json
import re
import dagger
from dagger import dag

COMPONENTS = ('thread-minion', 'team-workspace')
KATA_SUFFIX = '-kata'
KATA_LAYER = 'runtime/Dockerfile.layer'
KATA_PLAN = 'kata-layer.json'
KATA_STAGES = ('helper', 'compose')
BASE_ARCHIVE = '-base.oci.tar'
SYSTEM_ARCHIVE = '-system.oci.tar'
DOCKERFILE = '.managed-environments.Dockerfile'
WORKSPACE_HELPER = '/usr/local/bin/kata-workspace'
LAUNCH_ID = '00000000-0000-4000-8000-000000000001'
# The sandbox contract (sandboxes/environments/contract, described in
# apps/agent/scripts/sandbox_bundle.py): the launcher runs the agent the
# owner delivers into /var/lib/system-agent/current after verifying its
# .system-agent.sha256 digest. The check delivers a stand-in that echoes its
# arguments and exits 7, so the launcher's verification, argument and exit-status
# passing is proven.
CONTRACT = '/usr/local/share/system-sandbox/contract'
LAUNCHER = '/usr/local/bin/system-agent'
STAND_IN = ('mkdir -p /var/lib/system-agent/current/bin'
            " && printf '#!/bin/sh\\necho delivered \"$@\"\\nexit 7\\n' > /var/lib/system-agent/current/bin/system-agent"
            ' && sha256sum /var/lib/system-agent/current/bin/system-agent | cut -c1-64 > /var/lib/system-agent/current/.system-agent.sha256'
            ' && chmod 555 /var/lib/system-agent/current/bin/system-agent'
            ' && chmod 444 /var/lib/system-agent/current/.system-agent.sha256'
            ' && chmod 555 /var/lib/system-agent/current/bin /var/lib/system-agent/current /var/lib/system-agent')
# The environment Dockerfile's own pinned base; it carries git for the bundle checkout.
GIT_IMAGE = 'rust@sha256:114c7a4425406451c2866b6aafe69fe29b1b298832db1277d411ac73c82d04d6'
REVISION_LABEL = 'org.opencontainers.image.revision'
KATA_LABEL = 'dev.tryhamster.kata-layer.revision'
# The Docker request wrappers of the normal runtime, from the Kata source, and where
# they and the real CLI go (runtime/Dockerfile.standard-layer). The CLI is the thread
# image's docker:28.5.2-cli; the Compose plugin is the Kata layer's own, an Alpine build
# that needs the musl loader (the standard layer installs musl), taken from the same stage.
REQUEST_WRAPPERS = {'/usr/local/bin/docker': 'runtime/docker-request',
                    '/usr/local/bin/docker-compose': 'runtime/docker-compose-request'}
DOCKER = '/usr/local/bin/docker'
# Settings > Delivery's docker gate, from the System files (`environments/docker-gate`). In
# the normal-runtime image it stands at each wrapper's place on PATH and the wrapper moves
# beside the real CLI as `<tool>-request`; the gate says when the project turned Docker off
# (the lifecycle owner writes GATE_STATE) and otherwise runs the wrapper.
DOCKER_GATE = '/usr/local/lib/system/docker-gate'
GATE_STATE = '/sandbox/.system-minion/docker'


def request_path(target):
    """Where the normal-runtime image keeps the request wrapper for one PATH target."""
    return '/usr/libexec/openshell/' + target.rsplit('/', 1)[1] + '-request'

DOCKER_CLI = '/usr/libexec/openshell/docker'
COMPOSE_CLI = '/usr/libexec/openshell/docker-compose'
COMPOSE_PLUGIN = '/usr/libexec/docker/cli-plugins/docker-compose'
CLI_SOURCE = 'thread-minion'
# The Kata driver starts a guest from its image with no hosts file of its own, and a
# Docker build leaves the image's /etc/hosts empty, so `localhost` did not resolve in a
# Docker-capable delivery sandbox (Foundry, 30 Nov 2026: Studio's webhook and export
# tests failed there). Docker, Podman and Kubernetes mount their own over this one.
GUEST_HOSTS = '127.0.0.1\tlocalhost\n::1\tlocalhost ip6-localhost ip6-loopback\n'
MUSL_ARCHES = {'linux/amd64': 'x86_64', 'linux/arm64': 'aarch64'}


def require(condition, message):
    if not condition:
        raise ValueError(message)


async def parts(source, source_inputs, source_identity, platform, variables):
    """Each component's commit-independent base and the files its System commit adds."""
    identity, values = json.loads(source_identity), json.loads(variables)
    if (platform != 'linux/amd64' or not re.fullmatch('[a-f0-9]{40}', identity.get('commit_sha', ''))
            or set(values) != {'MODEL_PROVIDER', 'MODEL_ID'}
            or any(not re.fullmatch('[A-Za-z0-9][A-Za-z0-9._-]{0,127}', value) for value in values.values())):
        raise ValueError('Environment images require an accepted Linux AMD64 source and explicit model settings')
    environment = await source.file('sandboxes/environments/Dockerfile').contents()
    # The model variables stay part of this recipe's managed interface; the images no
    # longer compile definitions, so they take none of them.
    # The bases take nothing from a System commit but the Dockerfile itself: no source
    # files, no bundle, no commit argument, so their layers and the Kata layer applied
    # to them stay cached from commit to commit. The Kata layer's helper replaces
    # kata-workspace, so the Dockerfile skips compiling its own.
    recipe = dag.directory().with_new_file(DOCKERFILE, environment)
    bases = {name: recipe.docker_build(dockerfile=DOCKERFILE, platform=dagger.Platform(platform), target=name + '-base',
                                       build_args=[dagger.BuildArg(name='WORKSPACE_HELPER', value='external')])
             for name in COMPONENTS}
    context = (dag.directory().with_directory('.', source, exclude=['.git', 'target', 'dist-native'])
               .with_file('system.bundle', source_inputs.file('source.bundle'))
               .with_new_file(DOCKERFILE, environment))
    arguments = {'SOURCE': 'bundles', 'SYSTEM_SOURCE_COMMIT': identity['commit_sha']}
    systems = {name: context.docker_build(dockerfile=DOCKERFILE, platform=dagger.Platform(platform), target=name + '-system',
                                          build_args=[dagger.BuildArg(name=key, value=value) for key, value in arguments.items()])
               for name in COMPONENTS}
    return identity['commit_sha'], bases, systems


def finish(image, system, commit):
    """Add what a System commit changes on top of an image built without it."""
    return image.with_directory('/', system.rootfs()).with_label(REVISION_LABEL, commit)


def layer_file(plan, target):
    """The plan file the Kata layer copies to one target."""
    name, = (step['copy'] for step in plan['steps'] if step.get('target') == target)
    return name


def request_docker(image, docker_cli, plan, files):
    """Make `docker` request the move to the Kata guest, as Dockerfile.standard-layer does.

    The real CLI and Compose plugin answer help and version locally; the wrappers
    replace the CLI on PATH. Only the normal-runtime image gets this."""
    compose = layer_file(plan, COMPOSE_PLUGIN)
    # The base keeps the real CLI at /usr/local/bin/docker; it moves beside the
    # wrappers, and the gate's link takes its place (`with_symlink` refuses a path
    # that exists, which failed every environments build on 27 Nov 2026).
    image = image.with_file(DOCKER_CLI, docker_cli, permissions=0o755).without_file(DOCKER)
    for target in (COMPOSE_CLI, COMPOSE_PLUGIN):
        image = image.with_file(target, files[compose], permissions=int(plan['modes'][compose], 8))
    for target, name in plan['request_wrappers'].items():
        image = image.with_file(request_path(target), files[name], permissions=int(plan['modes'][name], 8))
        image = image.with_symlink(DOCKER_GATE, target)
    loader = plan['musl_loader']
    return image.with_file(loader['target'], files[loader['file']], permissions=int(plan['modes'][loader['file']], 8))


def variants(name, base, system, commit, plan, files, docker_cli):
    """The retained image and its Kata guest, both built from the same base."""
    helper = layer_file(plan, WORKSPACE_HELPER)
    image = base.with_file(WORKSPACE_HELPER, files[helper], permissions=int(plan['modes'][helper], 8))
    image = request_docker(image, docker_cli, plan, files)
    guest = apply_layer(base, plan, files).with_new_file('/etc/hosts', GUEST_HOSTS, permissions=0o644)
    return {name: finish(image, system, commit), name + KATA_SUFFIX: finish(guest, system, commit)}


def instructions(text):
    """Dockerfile instructions with continuations joined, comments and blank lines dropped."""
    result, pending = [], ''
    for line in text.splitlines():
        stripped = line.strip()
        if not pending and (not stripped or stripped.startswith('#')):
            continue
        if line.rstrip().endswith('\\'):
            pending += line.rstrip()[:-1]
            continue
        result.append((pending + line).strip())
        pending = ''
    require(not pending, 'Kata layer ends inside a continued instruction')
    return result


def layer_plan(text):
    """The final `FROM ${BASE}` stage of the Kata layer as ordered, bounded steps.

    Only the instructions that stage uses today are accepted; anything else fails
    closed so a changed layer is reviewed here instead of being half-applied."""
    rows = instructions(text)
    starts = [index for index, row in enumerate(rows) if row.split(None, 1)[0].upper() == 'FROM']
    finals = [index for index in starts if rows[index] == 'FROM ${BASE}']
    require(len(finals) == 1 and finals[0] == starts[-1], 'Kata layer must end with exactly one FROM ${BASE} stage')
    stages = {row.split()[-1] for row in (rows[index] for index in starts) if ' AS ' in row.upper()}
    require(set(KATA_STAGES) <= stages, 'Kata layer lacks its helper or compose stage')
    steps, files = [], []
    for row in rows[finals[0] + 1:]:
        keyword, _, rest = row.partition(' ')
        keyword, rest = keyword.upper(), rest.strip()
        if keyword == 'USER':
            require(re.fullmatch(r'[A-Za-z0-9_:-]{1,64}', rest), 'Unsupported Kata layer USER')
            steps.append({'user': rest})
        elif keyword == 'RUN':
            require(rest and not rest.startswith('--') and not rest.startswith('['), 'Kata layer RUN must use the shell form without flags')
            steps.append({'run': rest})
        elif keyword == 'COPY':
            words = rest.split()
            flags = [word for word in words if word.startswith('--')]
            paths = [word for word in words if not word.startswith('--')]
            stage = None
            for flag in flags:
                name, _, value = flag.partition('=')
                require(name == '--from' and value in KATA_STAGES and stage is None, 'Unsupported Kata layer COPY flag')
                stage = value
            require(len(paths) == 2 and paths[1].startswith('/') and not paths[1].endswith('/')
                    and not any(char in ''.join(paths) for char in '*?$'), 'Kata layer COPY must name one file and its absolute target')
            name = 'kata-layer-' + str(len(files)) + '.file'
            files.append({'name': name, 'stage': stage, 'path': paths[0]})
            steps.append({'copy': name, 'target': paths[1]})
        elif keyword == 'ENTRYPOINT':
            entrypoint = json.loads(rest)
            require(isinstance(entrypoint, list) and entrypoint and all(isinstance(item, str) for item in entrypoint),
                    'Kata layer ENTRYPOINT must use the exec form')
            steps.append({'entrypoint': entrypoint})
        else:
            raise ValueError('Unsupported Kata layer instruction ' + keyword)
    require(any('entrypoint' in step for step in steps), 'Kata layer must set its guest entrypoint')
    return steps, files


async def kata_layer(source_inputs, platform):
    """The verified Kata source and its layer plan, with each copied file resolved."""
    # Releases exports the frozen revision as the verified bundle's HEAD.
    checkout_container = (dag.container(platform=dagger.Platform(platform)).from_(GIT_IMAGE)
                          .with_file('/inputs/kata.bundle', source_inputs.file('kata.bundle'))
                          .with_exec(['sh', '-ec', 'git clone --quiet /inputs/kata.bundle /kata'
                                      ' && test -z "$(git -C /kata status --porcelain)"'
                                      ' && git -C /kata rev-parse --verify "HEAD^{commit}"'
                                      ' && rm -rf /kata/.git']))
    commit = (await checkout_container.stdout()).strip()
    require(re.fullmatch('[a-f0-9]{40}', commit), 'Kata source input requires its exact commit')
    checkout = checkout_container.directory('/kata')
    steps, files = layer_plan(await checkout.file(KATA_LAYER).contents())
    # Any valid base satisfies the unused final stage while only a helper stage is built.
    stage_arguments = [dagger.BuildArg(name='BASE', value=GIT_IMAGE)]
    stages = {name: checkout.docker_build(dockerfile=KATA_LAYER, platform=dagger.Platform(platform), target=name,
                                          build_args=stage_arguments) for name in KATA_STAGES}
    resolved = {row['name']: (stages[row['stage']].file(row['path']) if row['stage'] else checkout.file(row['path']))
                for row in files}
    # Record each copied file's mode where it was produced: Releases retains artifact bytes
    # but not modes, and the check and publication must apply the identical layer.
    modes = {}
    for row in files:
        owner = stages[row['stage']] if row['stage'] else dag.container(platform=dagger.Platform(platform)).from_(
            GIT_IMAGE).with_directory('/kata', checkout).with_workdir('/kata')
        mode = (await owner.with_exec(['stat', '-c', '%a', row['path']]).stdout()).strip()
        require(re.fullmatch('[0-7]{3,4}', mode), 'Kata layer file mode is unreadable: ' + row['path'])
        modes[row['name']] = mode
    # The normal runtime's Docker request wrappers, retained beside the layer's files.
    wrappers = {}
    for target, path in REQUEST_WRAPPERS.items():
        name = 'docker-request-' + str(len(wrappers)) + '.file'
        resolved[name], modes[name], wrappers[target] = checkout.file(path), '755', name
    loader = '/lib/ld-musl-' + MUSL_ARCHES[platform] + '.so.1'
    resolved['docker-request-musl.file'], modes['docker-request-musl.file'] = stages['compose'].file(loader), '755'
    plan = {'schema_version': 2, 'source_commit': commit, 'layer': KATA_LAYER, 'steps': steps,
            'files': [row['name'] for row in files] + list(wrappers.values()) + ['docker-request-musl.file'],
            'modes': modes, 'request_wrappers': wrappers,
            'musl_loader': {'target': loader, 'file': 'docker-request-musl.file'}}
    return plan, resolved


def apply_layer(image, plan, files):
    """Apply the Kata layer's final stage to an environment image, as `FROM ${BASE}` would."""
    for step in plan['steps']:
        if 'user' in step:
            image = image.with_user(step['user'])
        elif 'run' in step:
            image = image.with_exec(['/bin/sh', '-c', step['run']])
        elif 'copy' in step:
            # The mode recorded where the file was built, never the carrier's (retained
            # artifacts drop modes; Docker ignores a plugin that is not executable).
            image = image.with_file(step['target'], files[step['copy']], permissions=int(plan['modes'][step['copy']], 8))
        else:
            image = image.with_entrypoint(step['entrypoint'])
    return image.with_label(KATA_LABEL, plan['source_commit'])


async def check_docker(name, image, guest, plan, files):
    """The image's docker requests the move to the Kata guest unless the project turned
    Docker off; the guest's docker is real."""
    for target, wrapper in plan['request_wrappers'].items():
        require(await image.file(request_path(target)).contents() == await files[wrapper].contents(),
                name + ' must carry the Docker request wrapper at ' + request_path(target))
    # Docker off: the gate says so and fails before any request; help still answers.
    probe = ('set -e; mkdir -p "$(dirname ' + GATE_STATE + ')"; echo off > ' + GATE_STATE + ';'
             ' docker --version; status=0; docker run --rm example.invalid/none true 2>/tmp/off || status=$?;'
             ' test "$status" -eq 1; cat /tmp/off; ! kata-workspace capabilities | grep -q docker; rm ' + GATE_STATE)
    output = await sandbox_user(image).with_exec(['/bin/sh', '-c', probe]).stdout()
    require('Docker is off for this project.' in output,
            name + ' docker did not say Docker is off: ' + output[-400:])
    # Help and version run locally through the real CLI; any other call is retained as
    # the request the owner reads with `kata-workspace capabilities`, and exits 125.
    probe = ('set -e; docker --version; docker compose version; docker-compose version;'
             ' status=0; docker run --rm example.invalid/none true || status=$?;'
             ' test "$status" -eq 125; kata-workspace capabilities')
    output = await sandbox_user(image).with_exec(['/bin/sh', '-c', probe]).stdout()
    require(output.startswith('Docker version ') and '"capability":"docker"' in output,
            name + ' docker did not request the Docker-capable sandbox: ' + output[-400:])
    # The guest's docker reaches the guest's own daemon and must never request another move.
    probe = ('set -e; for tool in docker docker-compose; do'
             ' ! grep -q kata-workspace "$(readlink -f "$(command -v "$tool")")"; done;'
             ' docker --version; docker compose version; docker-compose version')
    await sandbox_user(guest).with_exec(['/bin/sh', '-c', probe]).sync()


def sandbox_user(image):
    """Run as the sandbox user in its workspace, as delivered work does."""
    return image.with_user('1000:1000').with_env_variable('HOME', '/sandbox').with_workdir('/sandbox')


async def check(name, image, guest, commit, plan, declared):
    """Prove one image and its Kata guest: the launcher contract and the layer's own smoke steps."""
    protocol = await image.with_exec([WORKSPACE_HELPER, 'protocol']).stdout()
    require(protocol == 'openshell-kata-workspace/1\n', 'Environment image lacks the workspace launcher protocol')
    require((await image.file(CONTRACT).contents()) == declared, 'Environment image must declare its sandbox contract')
    # The normal runtime's real launch (apps/agent/src/sandbox_owner/promotion.rs): the
    # helper runs the workload, then holds the transport. hold must stay up (timeout 124).
    launch = (f"{STAND_IN} && {{ {WORKSPACE_HELPER} run {LAUNCH_ID} '[\"{LAUNCHER}\",\"--help\"]'; test $? -eq 7; }}"
              f' && {{ timeout 5 {WORKSPACE_HELPER} hold {LAUNCH_ID}; test $? -eq 124; }}')
    output = await image.with_exec(['/bin/sh', '-c', launch]).stdout()
    require('delivered --help' in output, 'The launcher did not run the delivered agent')
    require(await image.label(REVISION_LABEL) == commit and not await image.label(KATA_LABEL),
            name + ' must carry only its System revision label')
    # The Kata guest publication will produce: building it runs the layer's own smoke steps.
    for path in ('/usr/local/sbin/openshell-kata-init', WORKSPACE_HELPER, LAUNCHER, CONTRACT):
        if await guest.file(path).size() <= 0:
            raise ValueError(name + ' Kata guest lacks ' + path)
    require((await guest.file(CONTRACT).contents()) == declared, name + ' Kata guest must declare its sandbox contract')
    # Read the file itself: a build step sees the engine's own hosts file mounted over it.
    require(await guest.file('/etc/hosts').contents() == GUEST_HOSTS, name + ' Kata guest must resolve localhost')
    require(await guest.label(REVISION_LABEL) == commit and await guest.label(KATA_LABEL) == plan['source_commit'],
            name + ' Kata guest must carry its System and Kata layer revisions')


async def test(source, source_inputs, source_identity, platform, variables):
    plan, files = await kata_layer(source_inputs, platform)
    commit, bases, systems = await parts(source, source_inputs, source_identity, platform, variables)
    declared = await source.file('sandboxes/environments/contract').contents()
    # Publication rebuilds both images from the retained archives, so check through the
    # same export and import round trip rather than the in-engine containers.
    platform_ = dagger.Platform(platform)
    bases = {name: dag.container(platform=platform_).import_(bases[name].as_tarball()) for name in COMPONENTS}
    systems = {name: dag.container(platform=platform_).import_(systems[name].as_tarball()) for name in COMPONENTS}
    docker_cli = bases[CLI_SOURCE].file(DOCKER)
    built = {name: variants(name, bases[name], systems[name], commit, plan, files, docker_cli) for name in COMPONENTS}
    await asyncio.gather(*(check(name, built[name][name], built[name][name + KATA_SUFFIX], commit, plan, declared)
                           for name in COMPONENTS),
                         *(check_docker(name, built[name][name], built[name][name + KATA_SUFFIX], plan, files)
                           for name in COMPONENTS))
    return json.dumps({'verified_images': list(COMPONENTS), 'kata_layer': plan['source_commit']}, sort_keys=True)


async def build(source, source_inputs, source_identity, platform, variables):
    output = dag.directory().with_file('LICENSE', source.file('LICENSE'))
    plan, files = await kata_layer(source_inputs, platform)
    _, bases, systems = await parts(source, source_inputs, source_identity, platform, variables)
    # Each multi-gigabyte archive is exported once, here: the transfer allowance is
    # measured on the files this build retains, so the check never exports an image.
    archives = {}
    for name in COMPONENTS:
        archives[name + BASE_ARCHIVE] = bases[name].as_tarball()
        archives[name + SYSTEM_ARCHIVE] = systems[name].as_tarball()
    sizes = dict(zip(archives, await asyncio.gather(*(archive.size() for archive in archives.values()))))
    if sum(sizes.values()) > 2 * 1024**3:
        raise ValueError('Environment archives exceed the managed transfer allowance: ' + json.dumps(sizes))
    for name, archive in archives.items():
        output = output.with_file(name, archive)
    output = output.with_new_file(KATA_PLAN, json.dumps(plan, indent=2, sort_keys=True) + '\n')
    for name, file in files.items():
        output = output.with_file(name, file)
    return output


async def publish(platform, artifacts, execution, registry_token, secret_versions, variables):
    """Publish both retained images and their Kata guests; return each immutable reference.

    Both are built from the retained base exactly as the check built them. While the
    base archive stays byte-identical between builds, the engine reuses the Kata layer
    from its cache and the registry already holds the guest's layers."""
    values, identity, versions = json.loads(variables), json.loads(execution), json.loads(secret_versions)
    base = values.get('REGISTRY_BASE', '')
    require(platform == 'linux/amd64' and set(values) == {'REGISTRY_BASE'} and set(versions) == {'REGISTRY_TOKEN'}
            and re.fullmatch(r'[a-z0-9-]+-docker\.pkg\.dev/[a-z][a-z0-9-]+/[a-z0-9._-]+', base),
            'Environment publication requires its configured registry base')
    commit, build_id = identity['source']['commit_sha'], identity.get('build_id', '')
    require(re.fullmatch(r'[a-f0-9]{40}', commit) and re.fullmatch(r'[a-f0-9]{64}', build_id),
            'Publication requires the complete managed build identity')
    retained = {row['name'] for row in identity['artifacts']}
    plan = json.loads(await artifacts.file(KATA_PLAN).contents())
    archives = {name + suffix for name in COMPONENTS for suffix in (BASE_ARCHIVE, SYSTEM_ARCHIVE)}
    require(plan.get('schema_version') == 2 and re.fullmatch(r'[a-f0-9]{40}', plan.get('source_commit', ''))
            and isinstance(plan.get('modes'), dict) and set(plan['modes']) == set(plan['files'])
            and isinstance(plan.get('request_wrappers'), dict) and set(plan['request_wrappers']) == set(REQUEST_WRAPPERS)
            and set(plan['request_wrappers'].values()) <= set(plan['files'])
            and isinstance(plan.get('musl_loader'), dict)
            and plan['musl_loader'].get('target') == '/lib/ld-musl-' + MUSL_ARCHES.get(platform, '') + '.so.1'
            and plan['musl_loader'].get('file') in plan['files']
            and archives | {KATA_PLAN} | set(plan['files']) <= retained,
            'Publication requires the retained images and Kata layer')
    files = {name: artifacts.file(name) for name in plan['files']}
    registry = base.split('/', 1)[0]
    tag = commit + '-' + platform.split('/')[1] + '-' + build_id
    selected = {}
    imported = {name: {suffix: dag.container(platform=dagger.Platform(platform)).import_(artifacts.file(name + suffix))
                       for suffix in (BASE_ARCHIVE, SYSTEM_ARCHIVE)} for name in COMPONENTS}
    docker_cli = imported[CLI_SOURCE][BASE_ARCHIVE].file(DOCKER)
    for name in COMPONENTS:
        selected.update(variants(name, imported[name][BASE_ARCHIVE], imported[name][SYSTEM_ARCHIVE], commit, plan, files,
                                 docker_cli))

    async def push(component, image):
        destination = base + '/' + component
        reference = await image.with_registry_auth(registry, 'oauth2accesstoken', registry_token).publish(destination + ':' + tag)
        require(re.fullmatch(re.escape(destination) + r'(?::[a-z0-9-]+)?@sha256:[a-f0-9]{64}', reference),
                'Registry did not return an immutable image digest')
        return component, {'component': component, 'platform': platform, 'source_commit': commit,
                           'kata_layer_commit': plan['source_commit'] if component.endswith(KATA_SUFFIX) else None,
                           'image': destination + '@' + reference.rsplit('@', 1)[1]}

    result = dict(await asyncio.gather(*(push(component, image) for component, image in selected.items())))
    return json.dumps(result, sort_keys=True)
