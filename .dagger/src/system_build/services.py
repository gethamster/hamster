"""Retain one service executable for native delivery and OCI publication."""
import json
import re
import dagger
from dagger import dag

BUILD = 'rust:1.98.1-bookworm@sha256:93ce27a88655056a51dbdd8f5f2d7ddc071c7b0070fb288a37b5a285fc83971e'
RUNTIME = 'gcr.io/distroless/cc-debian12@sha256:9dac0a79194e45a7da0158a9c6da57b217585af0786db3845d1f0ec1a0dd182f'


def model_broker(source, platform):
    if platform != 'linux/amd64':
        raise ValueError('The release service image requires Linux AMD64')
    return (dag.container(platform=dagger.Platform(platform)).from_(BUILD)
            .with_mounted_cache('/usr/local/cargo/registry', dag.cache_volume('system-service-registry'))
            .with_mounted_cache('/target', dag.cache_volume('system-model-broker-target'))
            .with_env_variable('CARGO_TARGET_DIR', '/target')
            .with_env_variable('CARGO_BUILD_JOBS', '2').with_env_variable('CARGO_INCREMENTAL', '0')
            .with_directory('/source', source, exclude=['target', '.git', 'dist-native'])
            .with_workdir('/source'))


def model_broker_output(source, platform):
    compiled = model_broker(source, platform).with_exec(['cargo', 'build', '--locked', '--release', '--manifest-path', 'packages/model-broker/Cargo.toml'])
    binary = compiled.file('/target/release/system-model-broker')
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
            or not re.fullmatch(r'[a-z0-9-]+-docker\.pkg\.dev/[a-z][a-z0-9-]+/[a-z0-9._-]+/system-model-broker', destination)
            or set(versions) != {'REGISTRY_TOKEN'}):
        raise ValueError('Invalid model broker publication binding')
    commit = identity['source']['commit_sha']
    if not re.fullmatch(r'[a-f0-9]{40}', commit) or not any(row['name'] == 'model-broker.oci.tar' for row in identity['artifacts']):
        raise ValueError('Publication requires accepted source and its retained OCI artifact')
    image = (dag.container(platform=dagger.Platform(platform)).import_(artifacts.file('model-broker.oci.tar'))
             .with_label('org.opencontainers.image.revision', commit)
             .with_registry_auth(destination.split('/', 1)[0], 'oauth2accesstoken', registry_token))
    reference = await image.publish(destination + ':' + commit)
    if not re.fullmatch(re.escape(destination) + r'(?::[a-f0-9]{40})?@sha256:[a-f0-9]{64}', reference):
        raise ValueError('Registry did not return an immutable digest')
    return json.dumps({'source_commit': commit, 'platform': platform, 'image': destination + '@' + reference.rsplit('@', 1)[1]}, sort_keys=True)
