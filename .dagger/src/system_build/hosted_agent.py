"""The signed Vertex image binds the AWS package by digest, never by a mutable tag."""
import json
import re

BEDROCK_MODEL = 'us.anthropic.claude-sonnet-4-6'
ARCHIVE = 'agent-bedrock.oci.tar'
PREFIX = 'com.tryhamster.hosted.'
REVISION = 'org.opencontainers.image.revision'


def companion(platform, variables):
    settings = json.loads(variables)
    if (platform == 'linux/amd64' and settings['EXECUTION_PROFILE'] == 'studio'
            and settings['SANDBOX_BACKEND'] == 'openshell' and settings['MODEL_PROVIDER'] == 'vertex'):
        return json.dumps(dict(settings, MODEL_PROVIDER='bedrock', MODEL_ID=BEDROCK_MODEL), sort_keys=True)
    return None


def labels(manifest, commit, build_id):
    execution = manifest['build']['execution']
    revision = manifest['application']['revision']
    deployment = manifest['artifacts']['nativeDeploymentId']
    sandbox = manifest['files']['sandbox/agent.tar.gz']
    if not (manifest['source']['gitCommit'] == commit and manifest['source']['dirty'] is False
            and manifest['platform']['os'] == 'Linux' and manifest['platform']['architecture'] == 'x86_64'
            and execution['profile'] == 'studio' and execution['sandboxBackend'] == 'openshell'
            and execution['modelProvider'] == 'bedrock' and execution['modelId'] == BEDROCK_MODEL
            and re.fullmatch('source:[0-9a-f]{64}', revision)
            and re.fullmatch('build:[0-9a-f]{32}', deployment)
            and re.fullmatch('[0-9a-f]{64}', sandbox) and 'sandbox/agent.json' in manifest['files']):
        raise ValueError('The AWS agent package does not match this build. Rebuild both agent images.')
    return {REVISION: commit, PREFIX + 'build': build_id, PREFIX + 'provider': 'bedrock',
            PREFIX + 'application': revision, PREFIX + 'deployment': deployment, PREFIX + 'sandbox': sandbox}


async def publish(image, primary, destination, commit, build_id):
    """Publish the retained sibling first. Its digest becomes part of the primary image."""
    manifest = json.loads(await image.file('/opt/system-native/manifest.json').contents())
    original = json.loads(await primary.file('/opt/system-native/manifest.json').contents())
    if (original['source']['gitCommit'] != commit or original['source']['dirty'] is not False or original['application'] != manifest['application']
            or original['build']['execution']['modelProvider'] != 'vertex'):
        raise ValueError('Agent source differs between providers. Rebuild both agent images.')
    for key, value in labels(manifest, commit, build_id).items():
        image = image.with_label(key, value)
    ref = await image.publish(destination + ':bedrock-' + build_id)
    if not re.fullmatch(re.escape(destination) + r'(?::bedrock-' + build_id + ')?@sha256:[a-f0-9]{64}', ref):
        raise ValueError('No immutable AWS agent digest. Check the registry and retry publication.')
    return (primary.with_label(PREFIX + 'bedrock', ref.rsplit('@', 1)[1])
            .with_label(PREFIX + 'build', build_id))
