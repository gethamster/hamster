"""Share the environment Dockerfile build between both retained OCI images."""
import json
import re
import dagger
from dagger import dag

COMPONENTS = ('thread-minion', 'team-workspace')


async def images(source, source_inputs, source_identity, platform, variables):
    identity, values = json.loads(source_identity), json.loads(variables)
    if (platform != 'linux/amd64' or not re.fullmatch('[a-f0-9]{40}', identity.get('commit_sha', ''))
            or set(values) != {'MODEL_PROVIDER', 'MODEL_ID'}
            or any(not re.fullmatch('[A-Za-z0-9][A-Za-z0-9._-]{0,127}', value) for value in values.values())):
        raise ValueError('Environment images require an accepted Linux AMD64 source and explicit model settings')
    # System's own snapshot is a project snapshot: the lifecycle owner's snapshot
    # builder makes it from .system/sandbox.Dockerfile, like any project's. No
    # release image carries it.
    environment = await source.file('sandboxes/environments/Dockerfile').contents()
    context = (dag.directory().with_directory('.', source, exclude=['.git', 'target', 'dist-native'])
               .with_file('system.bundle', source_inputs.file('source.bundle'))
               .with_file('sdk.bundle', source_inputs.file('sdk.bundle'))
               .with_new_file('.managed-environments.Dockerfile', environment))
    arguments = {'SOURCE': 'bundles', 'SYSTEM_SOURCE_COMMIT': identity['commit_sha'], **values}
    built = {name: context.docker_build(dockerfile='.managed-environments.Dockerfile',
                                       platform=dagger.Platform(platform), target=name,
                                       build_args=[dagger.BuildArg(name=key, value=value) for key, value in arguments.items()])
                   .with_label('org.opencontainers.image.revision', identity['commit_sha'])
             for name in COMPONENTS}
    return built


async def test(source, source_inputs, source_identity, platform, variables):
    built = await images(source, source_inputs, source_identity, platform, variables)
    for image in built.values():
        for path in ('/usr/local/bin/system-agent', '/usr/local/share/system-minion/source.sha256',
                     '/usr/local/share/system-minion/binary.sha256'):
            if await image.file(path).size() <= 0:
                raise ValueError('Environment image lacks a verified runtime input')
    sizes = {name: await image.as_tarball().size() for name, image in built.items()}
    if sum(sizes.values()) > 2 * 1024**3:
        raise ValueError('Environment archives exceed the managed transfer allowance: ' + json.dumps(sizes))
    return json.dumps({'verified_images': list(COMPONENTS), 'archive_bytes': sizes}, sort_keys=True)


async def build(source, source_inputs, source_identity, platform, variables):
    output = dag.directory().with_file('LICENSE', source.file('LICENSE'))
    for name, image in (await images(source, source_inputs, source_identity, platform, variables)).items():
        output = output.with_file(name + '.oci.tar', image.as_tarball())
    return output
