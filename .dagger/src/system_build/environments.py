"""Share the environment Dockerfile build between both retained OCI images."""
import json
import re
import dagger
from .services import BUILD
from dagger import dag

COMPONENTS = ('thread-minion', 'team-workspace', 'system-snapshot')


async def images(source, source_inputs, source_identity, platform, variables):
    identity, values = json.loads(source_identity), json.loads(variables)
    if (platform != 'linux/amd64' or not re.fullmatch('[a-f0-9]{40}', identity.get('commit_sha', ''))
            or set(values) != {'MODEL_PROVIDER', 'MODEL_ID'}
            or any(not re.fullmatch('[A-Za-z0-9][A-Za-z0-9._-]{0,127}', value) for value in values.values())):
        raise ValueError('Environment images require an accepted Linux AMD64 source and explicit model settings')
    environment = await source.file('sandboxes/environments/Dockerfile').contents()
    snapshot = await source.file('.system/sandbox.Containerfile').contents()
    for marker in ('ARG BASE\n', 'FROM scratch AS gitdeps\n', 'FROM ${BASE}\n'):
        if snapshot.count(marker) != 1:
            raise ValueError('Snapshot recipe structure changed; update its managed composition')
    snapshot = (snapshot.replace('ARG BASE\n', '', 1)
                .replace('FROM scratch AS gitdeps\n', 'FROM scratch AS gitdeps\nCOPY --from=source-bundles /sdk.git /github.com/gethamster/adam.git\n', 1)
                .replace('FROM ${BASE}\n', 'FROM thread-minion AS system-snapshot\n', 1))
    context = (dag.directory().with_directory('.', source, exclude=['.git', 'target', 'dist-native'])
               .with_file('system.bundle', source_inputs.file('source.bundle'))
               .with_file('sdk.bundle', source_inputs.file('sdk.bundle'))
               .with_new_file('.managed-environments.Dockerfile', environment + '\n' + snapshot))
    arguments = {'SOURCE': 'bundles', 'SYSTEM_SOURCE_COMMIT': identity['commit_sha'], **values}
    built = {name: context.docker_build(dockerfile='.managed-environments.Dockerfile',
                                       platform=dagger.Platform(platform), target=name,
                                       build_args=[dagger.BuildArg(name=key, value=value) for key, value in arguments.items()])
                   .with_label('org.opencontainers.image.revision', identity['commit_sha'])
             for name in COMPONENTS}
    # The Docker frontend exports this snapshot-only build argument as ENV.
    # Runtime settings must match the retained base image exactly.
    built['system-snapshot'] = built['system-snapshot'].without_env_variable('RUST')
    return built


async def test(source, source_inputs, source_identity, platform, variables):
    built = await images(source, source_inputs, source_identity, platform, variables)
    for image in built.values():
        for path in ('/usr/local/bin/system-agent', '/usr/local/share/system-minion/source.sha256',
                     '/usr/local/share/system-minion/binary.sha256'):
            if await image.file(path).size() <= 0:
                raise ValueError('Environment image lacks a verified runtime input')
    verification = (dag.container(platform=dagger.Platform(platform)).from_(BUILD)
                    .with_exec(['sh', '-ec', 'apt-get update && apt-get install -y --no-install-recommends python3 && rm -rf /var/lib/apt/lists/*'])
                    .with_file('/verify.py', source.file('scripts/verify-managed-snapshot.py'))
                    .with_file('/base.tar', built['thread-minion'].as_tarball())
                    .with_file('/snapshot.tar', built['system-snapshot'].as_tarball()))
    proof = json.loads(await verification.with_exec(['python3', '/verify.py', '/base.tar', '/snapshot.tar']).stdout())
    offline = (built['system-snapshot'].with_directory('/sandbox/repos/system', source, exclude=['.git', 'target'])
               .with_workdir('/sandbox/repos/system'))
    await offline.with_exec(['sh', '-ec', 'cp -a /usr/local/share/system-minion/seed/. /sandbox/; set -a; . /etc/system/sandbox.env; /etc/system/sandbox.verify']).sync()
    sizes = {name: await image.as_tarball().size() for name, image in built.items()}
    if sum(sizes.values()) > 2 * 1024**3:
        raise ValueError('Environment archives exceed the managed transfer allowance: ' + json.dumps(sizes))
    return json.dumps({'verified_images': list(COMPONENTS), 'snapshot': proof, 'offline_cache_verified': True, 'archive_bytes': sizes}, sort_keys=True)


async def build(source, source_inputs, source_identity, platform, variables):
    output = dag.directory().with_file('LICENSE', source.file('LICENSE'))
    for name, image in (await images(source, source_inputs, source_identity, platform, variables)).items():
        output = output.with_file(name + '.oci.tar', image.as_tarball())
    return output
