"""Produce the System helper once for managed release assembly."""
import json
from typing import Annotated
import dagger
from dagger import DefaultPath, dag, function, object_type
from . import services, agent, environments, hosted_agent
from .services import guarded

RUST = "rust@sha256:620dbcd124499c59e2406d3741574b5c5838cf9eb9656f0c3a03948f79b02959"
UBUNTU = "ubuntu@sha256:076e7bf82319619f28dd0aa9c02ab34b055ad37100395b4f49a2ffba04fb5e11"
PLATFORMS = {"linux/amd64": "linux-amd64", "linux/arm64": "linux-arm64"}
TOOLCHAIN = "1.98.0"


@object_type
class SystemBuild:
    @function
    def assemble_native_catalog(self, platform: str, artifact_inputs: dagger.Directory,
                                source_inputs: dagger.Directory,
                                source: Annotated[dagger.Directory, DefaultPath('/')], variables: str = '{}') -> dagger.Directory:
        values = json.loads(variables)
        scripts = {'darwin/arm64': 'managed-native-catalog.py', 'linux/amd64': 'managed-linux-catalog.py'}
        optional = {'SYSTEM_PROJECT_ID', 'SYSTEM_ARTIFACT_BUCKET'} if platform == 'linux/amd64' else set()
        if platform not in scripts or 'CATALOG_SPEC' not in values or set(values) - {'CATALOG_SPEC'} - optional:
            raise ValueError('Select a supported native catalog and its frozen baseline')
        packages = 'python3 git curl openssl ca-certificates'
        if platform == 'linux/amd64':
            packages += ' binutils libssl3 libstdc++6 libgcc-s1 libzstd1 zlib1g liblzma5 libbz2-1.0 libcurl4'
        container = (dag.container(platform=dagger.Platform('linux/amd64')).from_(UBUNTU)
                .with_exec(['sh', '-ec', 'apt-get update && apt-get install -y --no-install-recommends ' + packages + ' && rm -rf /var/lib/apt/lists/*'])
                .with_directory('/recipe', source).with_workdir('/recipe')
                .with_directory('/inputs', artifact_inputs).with_directory('/sources', source_inputs))
        for name in optional & set(values):
            container = container.with_env_variable(name, values[name])
        return (container.with_exec(['python3', 'scripts/' + scripts[platform], '--artifact-inputs', '/inputs',
                            '--source-inputs', '/sources', '--selection', values['CATALOG_SPEC'], '--output', '/output'])
                .directory('/output'))

    @function
    async def test_native_catalog(self, platform: str, artifact_inputs: dagger.Directory,
                                  source_inputs: dagger.Directory,
                                  source: Annotated[dagger.Directory, DefaultPath('/')], variables: str = '{}') -> str:
        entries = await self.assemble_native_catalog(platform, artifact_inputs, source_inputs, source, variables).entries()
        expected = {'darwin/arm64': {'system-native-local-darwin-arm64.json', 'assembly-receipt.json'},
                    'linux/amd64': {'system-native-local-linux-x86_64.json', 'provenance.json'}}
        if not expected[platform] | {'managed-assembly.json'} <= set(entries):
            raise ValueError('Native catalog assembly is incomplete')
        return json.dumps({'native_catalog_verified': True})

    @function
    async def test_components(self, platform: str, artifact_inputs: dagger.Directory,
                              source_inputs: dagger.Directory, source_identity: str,
                              source: Annotated[dagger.Directory, DefaultPath('/')], variables: str = '{}') -> str:
        entries = await self.assemble_components(platform, artifact_inputs, source_inputs, source_identity,
                                                  source, variables).entries()
        if set(entries) != {'assembly-inputs.json', 'native-components.tar.gz'}:
            raise ValueError('Native component assembly is incomplete')
        return json.dumps({'native_components_verified': True})

    @function
    def assemble_components(self, platform: str, artifact_inputs: dagger.Directory,
                            source_inputs: dagger.Directory, source_identity: str,
                            source: Annotated[dagger.Directory, DefaultPath('/')], variables: str = '{}') -> dagger.Directory:
        values = json.loads(variables)
        if set(values) != {'ASSEMBLY_SPEC'} or json.loads(values['ASSEMBLY_SPEC'])['platform'] != platform:
            raise ValueError('Exact native component assembly selection required')
        return (dag.container(platform=dagger.Platform('linux/amd64')).from_(UBUNTU)
                .with_exec(['sh', '-ec', 'apt-get update && apt-get install -y --no-install-recommends python3 git && rm -rf /var/lib/apt/lists/*'])
                .with_directory('/recipe', source).with_workdir('/recipe')
                .with_directory('/inputs', artifact_inputs).with_directory('/sources', source_inputs)
                .with_exec(['python3', 'scripts/managed-assembly.py', '--artifact-inputs', '/inputs',
                            '--source-inputs', '/sources', '--identity', source_identity,
                            '--selection', values['ASSEMBLY_SPEC'], '--output', '/output'])
                .directory('/output'))

    def container(self, platform: str, source: dagger.Directory, variables: str) -> dagger.Container:
        if platform not in PLATFORMS:
            raise ValueError("Use the enrolled native worker for macOS")
        packages = "build-essential ca-certificates git python3 pkg-config libssl-dev"
        if platform == "linux/arm64":
            packages += " clang"
        toolchain = dag.container(platform=dagger.Platform(platform)).from_(RUST)
        result = (dag.container(platform=dagger.Platform(platform)).from_(UBUNTU)
                  .with_exec(["sh", "-ec", "apt-get update && apt-get install -y --no-install-recommends " + packages + " && rm -rf /var/lib/apt/lists/*"])
                  .with_directory("/usr/local/rustup", toolchain.directory("/usr/local/rustup"))
                  .with_directory("/usr/local/cargo", toolchain.directory("/usr/local/cargo"))
                  .with_env_variable("PATH", "/usr/local/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin")
                  .with_env_variable("RUSTUP_HOME", "/usr/local/rustup")
                  .with_env_variable("CARGO_HOME", "/usr/local/cargo")
                  .with_env_variable("RUSTUP_TOOLCHAIN", TOOLCHAIN)
                  .with_mounted_cache("/usr/local/cargo/registry", dag.cache_volume("system-cargo-registry"))
                  .with_mounted_cache("/target", dag.cache_volume(f"system-target-{platform.replace('/', '-')}-{TOOLCHAIN}-release"))
                  .with_env_variable("CARGO_TARGET_DIR", "/target")
                  .with_env_variable("CARGO_INCREMENTAL", "0")
                  .with_directory("/source", source, exclude=["target", ".git", "dist-native"])
                  .with_workdir("/source"))
        if platform == "linux/arm64":
            result = result.with_env_variable("CC", "clang")
        for name, value in json.loads(variables).items():
            if name in {"PATH", "HOME", "CARGO_HOME", "CARGO_TARGET_DIR", "RUSTUP_HOME", "RUSTUP_TOOLCHAIN", "CARGO_BUILD_JOBS", "CARGO_INCREMENTAL", "CC"}:
                raise ValueError("Variable conflicts with the pinned toolchain")
            result = result.with_env_variable(name, value)
        return result

    @function
    async def test(self, platform: str, source: Annotated[dagger.Directory, DefaultPath("/")], variables: str = "{}") -> str:
        # One guarded run, so the second filter reuses the test binary the first compiled.
        return await (self.container(platform, source, variables)
                      .with_exec(guarded("/usr/local/cargo/registry", "/target", [
                          "sh", "-ec", "cargo test --locked --release -p system-setup --lib host_update"
                          " && cargo test --locked --release -p system-setup --lib native_host"]))).stdout()

    @function
    def build(self, platform: str, source: Annotated[dagger.Directory, DefaultPath("/")], variables: str = "{}") -> dagger.Directory:
        return (self.container(platform, source, variables)
                .with_exec(guarded("/usr/local/cargo/registry", "/target",
                                   ["cargo", "build", "--locked", "--release", "--bin", "system"], "/target/release/system"))
                .with_exec(["python3", "scripts/package-helper.py", "--binary", "/target/release/system", "--platform", PLATFORMS[platform], "--output", "/output"])
                .directory("/output"))

    @function
    async def test_environments(self, platform: str, source_inputs: dagger.Directory, source_identity: str,
                                source: Annotated[dagger.Directory, DefaultPath('/')], variables: str = '{}') -> str:
        return await environments.test(source, source_inputs, source_identity, platform, variables)

    @function
    async def build_environments(self, platform: str, source_inputs: dagger.Directory, source_identity: str,
                           source: Annotated[dagger.Directory, DefaultPath('/')], variables: str = '{}') -> dagger.Directory:
        return await environments.build(source, source_inputs, source_identity, platform, variables)

    @function
    async def publish_environments(self, platform: str, artifacts: dagger.Directory, execution: str,
                                   registry_token: dagger.Secret, secret_versions: str, variables: str = '{}') -> str:
        return await environments.publish(platform, artifacts, execution, registry_token, secret_versions, variables)

    @function
    async def test_studio(self, platform: str, source_inputs: dagger.Directory, source_identity: str,
                          source: Annotated[dagger.Directory, DefaultPath('/')], variables: str = '{}',
                          artifact_inputs: dagger.Directory | None = None) -> str:
        if json.loads(variables):
            raise ValueError('Studio has no build-variable overrides')
        return await services.test_tenant_image(source, platform, '{"COMPONENT":"studio"}',
                                               source_commit=json.loads(source_identity)['commit_sha'],
                                               source_inputs=source_inputs)

    @function
    def build_studio(self, platform: str, source_inputs: dagger.Directory, source_identity: str,
                     source: Annotated[dagger.Directory, DefaultPath('/')], variables: str = '{}',
                     artifact_inputs: dagger.Directory | None = None) -> dagger.Directory:
        if json.loads(variables):
            raise ValueError('Studio has no build-variable overrides')
        return services.tenant_image_output(source, platform, '{"COMPONENT":"studio"}',
                                            source_commit=json.loads(source_identity)['commit_sha'],
                                            source_inputs=source_inputs)

    @function
    async def test_agent(self, platform: str, source_inputs: dagger.Directory, source_identity: str,
                         source: Annotated[dagger.Directory, DefaultPath('/')], variables: str = '{}',
                         artifact_inputs: dagger.Directory | None = None) -> str:
        variants = [variables]
        aws = hosted_agent.companion(platform, variables)
        if aws:
            variants.append(aws)
        for variant in variants:
            entries = await agent.output(source, source_inputs, source_identity, platform, variant,
                                         artifact_inputs).directory('/output').entries()
            if not any(name.endswith('.tar.gz') for name in entries):
                raise ValueError('Agent package is missing')
        return json.dumps({'native_package_verified': True, 'variants': len(variants)})

    @function
    def build_agent(self, platform: str, source_inputs: dagger.Directory, source_identity: str,
                    source: Annotated[dagger.Directory, DefaultPath('/')], variables: str = '{}',
                    artifact_inputs: dagger.Directory | None = None) -> dagger.Directory:
        return agent.release(source, source_inputs, source_identity, platform, variables, artifact_inputs)

    @function
    async def test_sandbox_agent(self, platform: str, source_inputs: dagger.Directory, source_identity: str,
                                 source: Annotated[dagger.Directory, DefaultPath('/')], variables: str = '{}',
                                 artifact_inputs: dagger.Directory | None = None) -> str:
        entries = await self.build_sandbox_agent(platform, source_inputs, source_identity, source, variables,
                                                 artifact_inputs).entries()
        if sorted(entries) != ['agent.json', 'agent.tar.gz']:
            raise ValueError('Mac sandbox agent bundle is incomplete')
        return json.dumps({'sandbox_agent_bundle_verified': True, 'p384_studio_session_verified': True})

    @function
    def build_sandbox_agent(self, platform: str, source_inputs: dagger.Directory, source_identity: str,
                            source: Annotated[dagger.Directory, DefaultPath('/')], variables: str = '{}',
                            artifact_inputs: dagger.Directory | None = None) -> dagger.Directory:
        # The bundle runs in a Mac installation's Linux arm64 sandboxes whatever the worker runs.
        if platform != 'linux/arm64':
            raise ValueError('The Mac sandbox agent is a linux/arm64 build')
        return agent.sandbox_bundle(source, source_inputs, source_identity, variables, artifact_inputs)

    @function
    async def publish_agent(self, platform: str, artifacts: dagger.Directory, execution: str,
                            registry_token: dagger.Secret, secret_versions: str, variables: str = '{}') -> str:
        return await services.publish_tenant_image(platform, artifacts, execution, registry_token, secret_versions, variables)

    @function
    async def test_model_broker(self, platform: str, source: Annotated[dagger.Directory, DefaultPath("/")], variables: str = "{}") -> str:
        return await services.model_broker(source, platform).with_exec(services.model_broker_guarded(
            ["cargo", "test", "--locked", "--release", "--manifest-path", "packages/model-broker/Cargo.toml"])).stdout()

    @function
    def build_model_broker(self, platform: str, source: Annotated[dagger.Directory, DefaultPath("/")], variables: str = "{}") -> dagger.Directory:
        return services.model_broker_output(source, platform)

    @function
    async def publish_model_broker(self, platform: str, artifacts: dagger.Directory, execution: str,
                                   registry_token: dagger.Secret, secret_versions: str, variables: str = "{}") -> str:
        return await services.publish_model_broker(platform, artifacts, execution, registry_token, secret_versions, variables)

    @function
    async def test_tenant_service(self, platform: str, source: Annotated[dagger.Directory, DefaultPath('/')],
                                  variables: str = '{}', source_identity: str = '{}',
                                  source_inputs: dagger.Directory | None = None) -> str:
        return await services.test_tenant_image(source, platform, variables,
                                               source_commit=json.loads(source_identity).get('commit_sha'),
                                               source_inputs=source_inputs)

    @function
    def build_tenant_service(self, platform: str, source: Annotated[dagger.Directory, DefaultPath('/')],
                             variables: str = '{}', source_identity: str = '{}',
                             source_inputs: dagger.Directory | None = None) -> dagger.Directory:
        return services.tenant_image_output(source, platform, variables,
                                            source_commit=json.loads(source_identity).get('commit_sha'),
                                            source_inputs=source_inputs)

    @function
    async def publish_tenant_service(self, platform: str, artifacts: dagger.Directory, execution: str,
                                     registry_token: dagger.Secret, secret_versions: str, variables: str = '{}') -> str:
        return await services.publish_tenant_image(platform, artifacts, execution, registry_token, secret_versions, variables)
