"""Run the installation's dependency preparation in its target thread image."""
import importlib.util
import json
import tempfile
import re
from pathlib import Path

import dagger
from dagger import dag, function, object_type


def validate_request(platform, preparation, imported_image):
    request = json.loads(preparation)
    runtime, selection = request['runtime'], request['selection']
    if runtime['platform'] != platform or platform not in ('linux/amd64', 'linux/arm64'):
        raise ValueError('Preparation target differs from the requested platform')
    if any(request[key] != selection[key] for key in ('workspace', 'ecosystem', 'fingerprint')):
        raise ValueError('Preparation selection differs from its frozen request')
    if runtime['base_image'] != request['base_image'] or runtime['implementation'] != request['implementation_sha256']:
        raise ValueError('Preparation runtime differs from its frozen implementation')
    name = runtime.get('repository_name', 'repository')
    if not re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9._-]{0,127}', name):
        raise ValueError('Invalid thread repository directory')
    if imported_image:
        expected = runtime.get('base_archive_sha256', '')
        if not re.fullmatch(r'[0-9a-f]{64}', expected):
            raise ValueError('Imported base image requires an installation-pinned archive digest')
        # The trusted worker verifies these immutable bytes before invoking Dagger.
        # Exporting them here would duplicate a multi-GiB image within the worker limit.
    return request


@object_type
class DependencyPreparation:
    async def container(self, platform: str, source: dagger.Directory, preparation: str,
                  source_inputs: dagger.Directory | None = None,
                  base_image: dagger.File | None = None) -> dagger.Container:
        request = validate_request(platform, preparation, base_image is not None)
        runtime, selection = request['runtime'], request['selection']
        name = runtime.get('repository_name', 'repository')
        repository = '/sandbox/repos/' + name
        script = (Path(__file__).resolve().parents[2] / 'preparation.py').read_text()
        base = dag.container(platform=dagger.Platform(platform))
        base = base.import_(base_image) if base_image is not None else base.from_(request['base_image'])
        container = (base.with_user('0')
                     .with_exec(['sh', '-ec', 'mkdir -p /sandbox/.coding/home && chown 1000:1000 /sandbox /sandbox/.coding /sandbox/.coding/home'])
                     .with_user('1000:1000').with_workdir('/sandbox')
                     .without_entrypoint()
                     .with_directory(repository, source, owner='1000:1000')
                     .with_new_file('/opt/preparation.py', script)
                     .with_new_file('/opt/runtime.json', json.dumps(runtime))
                     .with_new_file('/opt/selection.json', json.dumps(selection))
                     .with_env_variable('HOME', '/sandbox/.coding/home'))
        arguments = ['python3', '/opt/preparation.py', 'prepare', '--repository', repository,
                     '--runtime', '/opt/runtime.json', '--selection', '/opt/selection.json',
                     '--output', '/sandbox/.prepared-output']
        if source_inputs is not None:
            container = container.with_directory('/opt/source-inputs', source_inputs)
            container = container.with_new_file('/opt/git-dependencies.json', json.dumps(request.get('git_dependencies', [])))
            arguments.extend(['--source-inputs', '/opt/source-inputs', '--git-dependencies', '/opt/git-dependencies.json'])
        return container.with_exec(arguments)

    @function
    async def verify(self, platform: str, source: dagger.Directory, preparation: str,
                     source_inputs: dagger.Directory | None = None,
                     base_image: dagger.File | None = None) -> str:
        request = validate_request(platform, preparation, base_image is not None)
        implementation = Path(__file__).resolve().parents[2] / 'preparation.py'
        spec = importlib.util.spec_from_file_location('installed_preparation', implementation)
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        # Inspect source only; dependency installation occurs exactly once, in build.
        with tempfile.TemporaryDirectory(prefix='preparation-verify-') as temporary:
            await source.export(temporary)
            descriptor = module.select(temporary, request['runtime'], request['selection'])
        return json.dumps({'status': 'verified', 'selection': descriptor}, sort_keys=True)

    @function
    async def build(self, platform: str, source: dagger.Directory, preparation: str,
              source_inputs: dagger.Directory | None = None,
              base_image: dagger.File | None = None) -> dagger.Directory:
        container = await self.container(platform, source, preparation, source_inputs, base_image)
        return container.directory('/sandbox/.prepared-output')
