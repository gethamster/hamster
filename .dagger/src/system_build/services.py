"""Retain one service executable for native delivery and OCI publication."""
import json
import re
import dagger
from dagger import dag
from . import hosted_agent
from .registry import username as registry_username

BUILD_TOOLCHAIN = '1.98.1'
BUILD = f'rust:{BUILD_TOOLCHAIN}-bookworm@sha256:93ce27a88655056a51dbdd8f5f2d7ddc071c7b0070fb288a37b5a285fc83971e'
RUNTIME = 'gcr.io/distroless/cc-debian12@sha256:9dac0a79194e45a7da0158a9c6da57b217585af0786db3845d1f0ec1a0dd182f'

# Cache volumes persist between builds of one project and branch (dagger.json
# declares the guard). Every cargo run holds scripts/cache-guard.sh's lock on the
# Cargo cache volume it mounts, stamps the source newer than any cached output
# (Git checkouts carry a 1970 mtime, which would make cargo reuse the previous
# commit's crates) and keeps each volume under its bound. Targets are keyed by
# platform, toolchain and profile.
CARGO_CACHE_GIB = '12'
TARGET_GIB = '40'


def guarded(cargo_cache, target, command, *fresh):
    """COMMAND under the cache guard; each FRESH file must come from this run."""
    checks = [arg for path in fresh for arg in ('--fresh', path)]
    return ['sh', 'scripts/cache-guard.sh', '--lock', cargo_cache + '/.cache-guard.lock',
            '--bound', cargo_cache, CARGO_CACHE_GIB, '--bound', target, TARGET_GIB, *checks, '--', *command]


def model_broker_guarded(command, *fresh):
    return guarded('/usr/local/cargo/registry', '/target', command, *fresh)


def model_broker(source, platform):
    if platform != 'linux/amd64':
        raise ValueError('The release service image requires Linux AMD64')
    return (dag.container(platform=dagger.Platform(platform)).from_(BUILD)
            .with_mounted_cache('/usr/local/cargo/registry', dag.cache_volume('system-service-registry'))
            .with_mounted_cache('/target', dag.cache_volume(f"system-model-broker-target-{platform.replace('/', '-')}-{BUILD_TOOLCHAIN}-release"))
            .with_env_variable('CARGO_TARGET_DIR', '/target')
            .with_env_variable('CARGO_INCREMENTAL', '0')
            .with_directory('/source', source, exclude=['target', '.git', 'dist-native'])
            .with_workdir('/source'))


def model_broker_output(source, platform):
    compiled = (model_broker(source, platform)
                .with_exec(model_broker_guarded(['cargo', 'build', '--locked', '--release', '--manifest-path', 'packages/model-broker/Cargo.toml'],
                                                '/target/release/system-model-broker'))
                .with_exec(['sh', '-ec', 'mkdir -p /output && cp /target/release/system-model-broker /output/system-model-broker']))
    binary = compiled.file('/output/system-model-broker')
    runtime = (dag.container(platform=dagger.Platform(platform)).from_(RUNTIME)
               .with_file('/usr/local/bin/system-model-broker', binary)
               .with_file('/usr/share/licenses/oss-system/LICENSE', source.file('LICENSE'))
               .with_user('65532:65532').with_exposed_port(8080)
               .with_entrypoint(['/usr/local/bin/system-model-broker']))
    return (dag.directory().with_file('system-model-broker', binary)
            .with_file('LICENSE', source.file('LICENSE')).with_file('model-broker.oci.tar', runtime.as_tarball()))


async def publish_model_broker(platform, artifacts, execution, registry_token, secret_versions, variables):
    values, identity, versions = json.loads(variables), json.loads(execution), json.loads(secret_versions)
    destination = values.get('REGISTRY_IMAGE', '')
    if (platform != 'linux/amd64' or set(values) != {'REGISTRY_IMAGE'}
            or registry_username(destination, 'system-model-broker') not in {'AWS', 'oauth2accesstoken'}
            or set(versions) != {'REGISTRY_TOKEN'}):
        raise ValueError('Invalid model broker publication binding')
    commit = identity['source']['commit_sha']
    build_id = identity.get('build_id', '')
    if not re.fullmatch(r'[a-f0-9]{64}', build_id):
        raise ValueError('Publication requires the complete managed build identity')
    if not re.fullmatch(r'[a-f0-9]{40}', commit) or not any(row['name'] == 'model-broker.oci.tar' for row in identity['artifacts']):
        raise ValueError('Publication requires accepted source and its retained OCI artifact')
    image = (dag.container(platform=dagger.Platform(platform)).import_(artifacts.file('model-broker.oci.tar'))
             .with_label('org.opencontainers.image.revision', commit)
             .with_registry_auth(destination.split('/', 1)[0], registry_username(destination), registry_token))
    reference = await image.publish(destination + ':' + commit + '-' + build_id)
    if not re.fullmatch(re.escape(destination) + r'(?::[a-f0-9-]+)?@sha256:[a-f0-9]{64}', reference):
        raise ValueError('Registry did not return an immutable digest')
    return json.dumps({'source_commit': commit, 'platform': platform, 'image': destination + '@' + reference.rsplit('@', 1)[1]}, sort_keys=True)


TENANT_RECIPES = {
    'studio': ('apps/studio/Dockerfile', '/usr/local/bin/studio', {}),
    'sandbox-access': ('packages/sandbox-access/Dockerfile', '/usr/local/bin/system-sandbox-access',
                       {'BUILD_IMAGE': BUILD, 'RUNTIME_IMAGE': RUNTIME}),
    'sandbox-preview': ('packages/sandbox-preview/Dockerfile', '/usr/local/bin/system-sandbox-preview',
                        {'BUILD_IMAGE': BUILD, 'RUNTIME_IMAGE': RUNTIME,
                         'WEB_BUILD_IMAGE': 'node:24.13.1-bookworm-slim@sha256:a81a03dd965b4052269a57fac857004022b522a4bf06e7a739e25e18bce45af2'}),
}


# Studio's source revision, written after its compile so unchanged backends stay cached;
# Studio reads it beside its executable for error telemetry.
STUDIO_REVISION = '/usr/local/bin/studio.revision'


def tenant_image(source, platform, variables, *, source_commit=None, source_inputs=None):
    values = json.loads(variables)
    if platform not in {'linux/amd64', 'linux/arm64'} or set(values) != {'COMPONENT'}:
        raise ValueError('Select one Linux tenant service')
    component = values['COMPONENT']
    if component not in TENANT_RECIPES:
        raise ValueError('Unknown tenant service')
    dockerfile, binary, arguments = TENANT_RECIPES[component]
    if component == 'studio' and source_commit:
        arguments = {**arguments, 'SYSTEM_SOURCE_COMMIT': source_commit}
    if component == 'studio':
        # Studio links private adam crates; Releases supplies them as the `sdk` source input
        # (.dagger/studio.json), and the Dockerfile builds from that bundle, not the network.
        if source_inputs is None:
            raise ValueError('Studio needs the adam `sdk` source input')
        source = source.with_file('.release-inputs/sdk.bundle', source_inputs.file('sdk.bundle'))
    image = source.docker_build(dockerfile=dockerfile, platform=dagger.Platform(platform),
                                build_args=[dagger.BuildArg(name=key, value=value) for key, value in arguments.items()])
    return component, binary, image


async def test_tenant_image(source, platform, variables, *, source_commit=None, source_inputs=None):
    component, binary, image = tenant_image(source, platform, variables, source_commit=source_commit,
                                            source_inputs=source_inputs)
    if await image.file(binary).size() <= 0 or await image.file('/usr/share/licenses/oss-system/LICENSE').size() <= 0:
        raise ValueError('The built image lacks its executable or license')
    if component == 'sandbox-access' and await image.file('/usr/local/bin/system-sandbox-credential-relay').size() <= 0:
        raise ValueError('The access image lacks its credential relay')
    if component == 'studio' and source_commit:
        if (await image.file(STUDIO_REVISION).contents()).strip() != source_commit:
            raise ValueError('The Studio image does not name its source revision')
    return json.dumps({'component': component, 'image_build_verified': True}, sort_keys=True)


def tenant_image_output(source, platform, variables, *, source_commit=None, source_inputs=None):
    component, binary, image = tenant_image(source, platform, variables, source_commit=source_commit,
                                            source_inputs=source_inputs)
    native_path = 'studio/bin/studio' if component == 'studio' else 'bin/' + binary.rsplit('/', 1)[1]
    native = (dag.directory().with_file(native_path, image.file(binary))
              .with_file('LICENSE', source.file('LICENSE')))
    if component == 'studio':
        native = (native.with_directory('studio/web', image.directory('/app/web'))
                  .with_directory('studio/migrations', source.directory('apps/studio/server/crates/studio-db/migrations')))
        if source_commit:
            native = native.with_file('studio/bin/studio.revision', image.file(STUDIO_REVISION))
    elif component == 'sandbox-preview':
        native = native.with_directory('web', image.directory('/app/web'))
    else:
        native = native.with_file('bin/system-sandbox-credential-relay', image.file('/usr/local/bin/system-sandbox-credential-relay'))
    # pigz writes standard gzip on every core; single-threaded gzip took ~35 s for Studio's 715 MB payload.
    archive = (dag.container(platform=dagger.Platform(platform)).from_(BUILD)
               .with_exec(['sh', '-ec', 'apt-get update && apt-get install -y --no-install-recommends pigz && rm -rf /var/lib/apt/lists/*'])
               .with_directory('/payload', native).with_workdir('/payload')
               # Hosted volumes propagate setgid to directories. The importer rejects special bits.
               .with_exec(['sh', '-ec', 'find . -type d -perm -2000 -exec chmod g-s {} + && '
                                        'tar --sort=name --mtime=@0 --owner=0 --group=0 --numeric-owner -cf - . | pigz -n > /native.tar.gz'])
               .file('/native.tar.gz'))
    output = (dag.directory().with_file(component + '.oci.tar', image.as_tarball())
              .with_file(component + '-native-' + platform.replace('/', '-') + '.tar.gz', archive)
              .with_file(binary.rsplit('/', 1)[1], image.file(binary))
              .with_file('LICENSE', source.file('LICENSE')))
    if component == 'sandbox-access':
        output = output.with_file('system-sandbox-credential-relay', image.file('/usr/local/bin/system-sandbox-credential-relay'))
    if component == 'studio' and platform == 'linux/amd64':
        cli = (dag.container(platform=dagger.Platform(platform)).from_(BUILD)
               .with_directory('/runner', source.directory('apps/cli/runner'),
                               include=['Cargo.toml', 'Cargo.lock', 'src/**', 'build-mac.sh'])
               .with_workdir('/runner').with_exec(['sh', 'build-mac.sh']))
        output = output.with_directory('.', cli.directory('/output'))
    return output


async def publish_tenant_image(platform, artifacts, execution, registry_token, secret_versions, variables):
    values, identity, versions = json.loads(variables), json.loads(execution), json.loads(secret_versions)
    component, destination = values.get('COMPONENT'), values.get('REGISTRY_IMAGE', '')
    if (platform not in {'linux/amd64', 'linux/arm64'} or component not in {*TENANT_RECIPES, 'agent', 'thread-minion', 'team-workspace'}
            or set(values) != {'COMPONENT', 'REGISTRY_IMAGE'} or set(versions) != {'REGISTRY_TOKEN'}
            or registry_username(destination, component) not in {'AWS', 'oauth2accesstoken'}):
        raise ValueError('Invalid tenant service publication binding')
    commit = identity['source']['commit_sha']
    build_id = identity.get('build_id', '')
    if not re.fullmatch(r'[a-f0-9]{64}', build_id):
        raise ValueError('Publication requires the complete managed build identity')
    archive = component + '.oci.tar'
    if not re.fullmatch(r'[a-f0-9]{40}', commit) or not any(row['name'] == archive for row in identity['artifacts']):
        raise ValueError('Publication requires the retained service image')
    image = (dag.container(platform=dagger.Platform(platform)).import_(artifacts.file(archive))
             .with_label('org.opencontainers.image.revision', commit)
             .with_registry_auth(destination.split('/', 1)[0], registry_username(destination), registry_token))
    if component == 'agent' and any(row['name'] == hosted_agent.ARCHIVE for row in identity['artifacts']):
        if platform != 'linux/amd64':
            raise ValueError('The AWS agent requires Linux AMD64. Check the publication inputs.')
        sibling = (dag.container(platform=dagger.Platform(platform)).import_(artifacts.file(hosted_agent.ARCHIVE))
                   .with_registry_auth(destination.split('/', 1)[0], registry_username(destination), registry_token))
        image = await hosted_agent.publish(sibling, image, destination, commit, build_id)
    reference = await image.publish(destination + ':' + commit + '-' + platform.split('/')[1] + '-' + build_id)
    if not re.fullmatch(re.escape(destination) + r'(?::[a-z0-9-]+)?@sha256:[a-f0-9]{64}', reference):
        raise ValueError('Registry did not return an immutable service digest')
    return json.dumps({'source_commit': commit, 'component': component, 'platform': platform,
                       'image': destination + '@' + reference.rsplit('@', 1)[1]}, sort_keys=True)
