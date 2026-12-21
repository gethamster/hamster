"""Build native Agent packages and their OCI image from the same retained files."""
import json
import dagger
from dagger import dag
from . import hosted_agent, mac_sandbox
from .services import BUILD, BUILD_TOOLCHAIN, guarded

RUNTIME = 'debian:bookworm-slim@sha256:3783cc01769c7b2b1b83a5c5ad96c815348e28ed7da68e2e3687004faa906251'


def output(source, source_inputs, source_identity, platform, variables, artifact_inputs=None):
    if platform not in {'linux/amd64', 'linux/arm64'}:
        raise ValueError('Use the enrolled native worker for macOS')
    values = json.loads(variables)
    required = {'EXECUTION_PROFILE', 'SANDBOX_BACKEND', 'MODEL_PROVIDER', 'MODEL_ID', 'CONTEXT_WINDOW_TOKENS'}
    if set(values) != required:
        raise ValueError('Explicit Agent execution settings are required')
    # Cargo, build scripts and proc macros always run on the x86 worker. Only the
    # packaged executable runs under the target runner, including the session probe.
    arm = platform == 'linux/arm64'
    packages = 'python3 libssl-dev pkg-config clang cmake'
    if arm:
        packages += ' g++-aarch64-linux-gnu libssl-dev:arm64 qemu-user'
    setup = ('dpkg --add-architecture arm64 && ' if arm else '') + (
        'apt-get update && apt-get install -y --no-install-recommends ' + packages
        + ' && rm -rf /var/lib/apt/lists/*')
    if arm:
        setup += ' && rustup target add aarch64-unknown-linux-gnu'
    container = (dag.container(platform=dagger.Platform('linux/amd64')).from_(BUILD)
                 .with_exec(['sh', '-ec', setup])
                 # Agent projects build concurrently on one engine. Cargo's download lock lives in
                 # CARGO_HOME, so the whole home is the shared volume, not only registry/ and git/.
                 .with_mounted_cache('/cargo-home', dag.cache_volume('system-agent-cargo-home'))
                 .with_env_variable('CARGO_HOME', '/cargo-home')
                 .with_mounted_cache('/target', dag.cache_volume(f"system-agent-{platform.replace('/', '-')}-{BUILD_TOOLCHAIN}-release"))
                 .with_directory('/recipe', source, exclude=['.git', 'target', 'dist-native'])
                 .with_directory('/inputs', source_inputs).with_workdir('/recipe'))
    command = ['python3', 'scripts/managed-agent.py', '--inputs', '/inputs',
               '--identity', source_identity, '--cache', '/target', '--output', '/output']
    if artifact_inputs is not None:
        # An `oss-verdict` input is delivered in the sandbox agent; without one the
        # package is built as before.
        container = container.with_directory('/artifacts', artifact_inputs)
        command += ['--artifact-inputs', '/artifacts']
    if arm:
        command += ['--target', 'aarch64-unknown-linux-gnu']
    for name, value in values.items():
        container = container.with_env_variable(name, value)
    # managed-agent.py builds from a fresh clone of the admitted commit, so its source is
    # always newer than the cached output and its retained packages are keyed by commit.
    # The guard still serialises the shared volumes and bounds them: they persist across
    # commits, and each commit retains its package in the cache.
    return container.with_exec(guarded('/cargo-home', '/target', command))


def release(source, source_inputs, source_identity, platform, variables, artifact_inputs=None):
    built = output(source, source_inputs, source_identity, platform, variables, artifact_inputs)
    files = built.directory('/output').with_file('agent.oci.tar', package_image(built, platform).as_tarball())
    aws = hosted_agent.companion(platform, variables)
    if aws:
        # Use the same source, SDK, compiler and Verdict input. managed-agent.py
        # keys the package cache on execution settings and compiles its own sandbox.
        sibling = output(source, source_inputs, source_identity, platform, aws, artifact_inputs)
        files = files.with_file(hosted_agent.ARCHIVE, package_image(sibling, platform).as_tarball())
    return files


def sandbox_bundle(source, source_inputs, source_identity, variables, artifact_inputs=None):
    """The Mac `sandbox-agent` payload: the Linux arm64 sandbox agent of one Agent build.

    A Mac owner delivers a Linux agent into its sandboxes, which its own Mac package cannot
    carry. Its `sandbox/agent.json` and `agent.tar.gz` are the bundle directory
    scripts/native-local-darwin-build.py takes as the sandbox agent's --upstream-source,
    so the Mac sandbox agent is built from the same commit and SDK as the agent."""
    model = mac_sandbox.local_model(variables)
    built = output(source, source_inputs, source_identity, 'linux/arm64', variables, artifact_inputs)
    return (built.with_exec(['sh', '-ec',
                             'mkdir /bundle && tar -xzf /output/*.tar.gz -C /bundle --strip-components=2 '
                             '--wildcards "*/sandbox/agent.json" "*/sandbox/agent.tar.gz" '
                             '&& test "$(ls /bundle | tr "\\n" " ")" = "agent.json agent.tar.gz "'])
            # Probe the binary in the retained inner archive, not the host agent.
            # A stale executable must not pass by ignoring an unfamiliar argument.
            .with_new_file('/expected-model.env', model)
            .with_exec(['sh', '-ec', 'mkdir /probe && tar -xzf /bundle/agent.tar.gz -C /probe bin/system-agent model.env '
                        '&& cmp /expected-model.env /probe/model.env '
                        '&& reply=$(qemu-aarch64 /probe/bin/system-agent check-p384-session) '
                        '&& test "$reply" = "P-384 Studio session verified" && echo "$reply"'])
            .directory('/bundle'))


def package_image(built, platform):
    payload = (built.with_exec(['sh', '-ec', 'mkdir /payload && tar -xzf /output/*.tar.gz -C /payload --strip-components=1'])
               .directory('/payload'))
    image = (dag.container(platform=dagger.Platform(platform)).from_(RUNTIME)
             .with_exec(['sh', '-ec', 'apt-get update && apt-get install -y --no-install-recommends python3 ca-certificates libssl3 && rm -rf /var/lib/apt/lists/* && useradd --uid 10001 --user-group --no-create-home system-native'])
             .with_directory('/opt/system-native', payload)
             # Seals the package: root owns it and the agent runs as another user on a
             # read-only root, so the launcher takes its hashes from the manifest instead of
             # reading 150 MB at every start (apps/agent/scripts/native_package.py,
             # adopt_seal). The second step fails the build when the launcher would not
             # accept the seal, so the image never ships with the slow start unnoticed.
             .with_exec(['sh', '-ec', 'h=$(sha256sum /opt/system-native/manifest.json); '
                         'printf "%s\\n" "${h%% *}" > /opt/system-native.seal'])
             .with_user('10001:10001')
             .with_exec(['python3', '-B', '-c',
                         'import importlib.util as u, pathlib, sys; '
                         's = u.spec_from_file_location("p", "/opt/system-native/bin/native_package.py"); '
                         'p = u.module_from_spec(s); s.loader.exec_module(p); '
                         'sys.exit(0 if p.adopt_seal(pathlib.Path("/opt/system-native"), mounted_read_only=False) '
                         'else "The package seal is not accepted")'])
             .with_exposed_port(8080)
             .with_entrypoint(['python3', '/opt/system-native/bin/native_package.py', 'launch', '--package',
                               '/opt/system-native', '--', '--host', '0.0.0.0', '--port', '8080']))
    return image
