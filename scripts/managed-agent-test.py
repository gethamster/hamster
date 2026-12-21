#!/usr/bin/env python3
"""The oss-verdict artifact input of the managed Agent build and the sandbox agent that carries it."""
import hashlib
import importlib.util
import io
import json
from pathlib import Path
import struct
import tarfile
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parent.parent


def load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


managed = load('managed_agent', ROOT / 'scripts/managed-agent.py')
bundle = load('sandbox_bundle', ROOT / 'apps/agent/scripts/sandbox_bundle.py')
ELF = b'\x7fELF\x02\x01\x01' + bytes(11) + struct.pack('<HH', 2, 62) + bytes(44)


hosted = load('hosted_agent', ROOT / '.dagger/src/system_build/hosted_agent.py')


class HostedBuild(unittest.IsolatedAsyncioTestCase):
    def test_only_the_hosted_profile_builds_both_providers(self):
        values = dict(EXECUTION_PROFILE='studio', SANDBOX_BACKEND='openshell', MODEL_PROVIDER='vertex',
                      MODEL_ID='model', CONTEXT_WINDOW_TOKENS='200000')
        aws = hosted.companion('linux/amd64', json.dumps(values))
        self.assertEqual(json.loads(aws), dict(values, MODEL_PROVIDER='bedrock', MODEL_ID=hosted.BEDROCK_MODEL))
        self.assertIsNone(hosted.companion('linux/amd64', aws))
        self.assertIsNone(hosted.companion('linux/arm64', json.dumps(values)))
        self.assertIsNone(hosted.companion('linux/amd64', json.dumps(dict(values, SANDBOX_BACKEND='docker'))))

    async def test_retained_package_is_bound_by_digest_and_same_source(self):
        commit, build = 'a' * 40, 'b' * 64
        destination = 'registry.example/agent'
        execution = dict(profile='studio', sandboxBackend='openshell', modelProvider='bedrock',
                         modelId=hosted.BEDROCK_MODEL)
        package = dict(build=dict(execution=execution), source=dict(gitCommit=commit, dirty=False),
                       application=dict(revision='source:' + 'c' * 64),
                       artifacts=dict(nativeDeploymentId='build:' + 'd' * 32),
                       files={'sandbox/agent.tar.gz': 'e' * 64, 'sandbox/agent.json': 'f' * 64},
                       platform=dict(os='Linux', architecture='x86_64'))
        def image(manifest):
            i = mock.Mock()
            i.with_label.return_value = i
            i.file.return_value.contents = mock.AsyncMock(return_value=json.dumps(manifest))
            i.publish = mock.AsyncMock(return_value=destination + '@sha256:' + '1' * 64)
            return i
        original = image(dict(package, build=dict(execution=dict(execution, modelProvider='vertex'))))
        sibling = image(package)
        await hosted.publish(sibling, original, destination, commit, build)
        sibling.publish.assert_awaited_once_with(destination + ':bedrock-' + build)
        original.with_label.assert_any_call(hosted.PREFIX + 'bedrock', 'sha256:' + '1' * 64)
        for bad in (dict(package, source=dict(gitCommit='9' * 40, dirty=False)),
                    dict(package, files={'sandbox/agent.tar.gz': 'e' * 64}),
                    dict(package, build=dict(execution=dict(execution, modelProvider='vertex')))):
            rejected = image(bad)
            with self.assertRaises(ValueError):
                await hosted.publish(rejected, original, destination, commit, build)
            rejected.publish.assert_not_called()


class ExecutionSettings(unittest.TestCase):
    def test_bedrock_keeps_the_exact_profile_without_build_credentials(self):
        values = {'EXECUTION_PROFILE': 'studio', 'SANDBOX_BACKEND': 'openshell',
                  'MODEL_PROVIDER': 'bedrock', 'MODEL_ID': 'us.anthropic.claude-sonnet-4-6',
                  'CONTEXT_WINDOW_TOKENS': '32000'}
        with mock.patch.dict(managed.os.environ, values, clear=True):
            self.assertEqual(managed.settings(), values)
        for invalid in ('https://bedrock.example/model', "model'; exit 1", 'model\nother'):
            with self.subTest(invalid=invalid), mock.patch.dict(managed.os.environ,
                    {**values, 'MODEL_ID': invalid}, clear=True):
                with self.assertRaises(ValueError):
                    managed.settings()


def supplied(root, *, platform='linux/amd64', state='succeeded', passed=True, binary=ELF):
    """An artifact-input directory holding one oss-verdict build, as the worker stages it."""
    artifacts = root / 'oss-verdict/artifacts'
    artifacts.mkdir(parents=True)
    (artifacts / 'oss-verdict').write_bytes(ELF)
    (artifacts / 'LICENSE').write_text('license\n')
    rows = [{'name': name, 'sha256': hashlib.sha256(data).hexdigest(), 'size': len(data)}
            for name, data in (('oss-verdict', binary), ('LICENSE', b'license\n'))]
    receipt = {'build': {'id': 'build-1', 'state': state, 'source': {'commit_sha': 'a' * 40, 'tree_sha': 'b' * 40},
                         'configuration': {'platform': platform, 'required_checks': ['test']}},
               'result': {'outcome': {'status': 'succeeded', 'artifacts': rows,
                                      'checks': [{'name': 'test', 'passed': passed, 'evidence_sha256': 'c' * 64}]}}}
    (root / 'oss-verdict/receipt.json').write_text(json.dumps(receipt))
    return root


class VerdictInput(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        for name, value in (('system', 'Linux'), ('machine', 'x86_64')):
            patch = mock.patch.object(managed.platform, name, return_value=value)
            patch.start()
            self.addCleanup(patch.stop)

    def test_a_build_given_no_input_delivers_none(self):
        self.assertIsNone(managed.verdict(None))
        self.assertIsNone(managed.verdict(self.root))

    def test_a_verified_input_is_identified_by_its_commit_receipt_and_files(self):
        found = managed.verdict(supplied(self.root))
        self.assertEqual(found['directory'], self.root / 'oss-verdict/artifacts')
        self.assertEqual(found['identity']['commit'], 'a' * 40)
        self.assertEqual(found['identity']['files']['oss-verdict'], hashlib.sha256(ELF).hexdigest())
        self.assertRegex(found['identity']['receipt_sha256'], '^[a-f0-9]{64}$')

    def test_arm_cross_build_admits_only_target_verdict_on_x86(self):
        arm = ELF[:18] + struct.pack('<H', 183) + ELF[20:]
        supplied(self.root, platform='linux/arm64', binary=arm)
        (self.root / 'oss-verdict/artifacts/oss-verdict').write_bytes(arm)
        found = managed.verdict(self.root, 'aarch64-unknown-linux-gnu')
        self.assertEqual(found['identity']['files']['oss-verdict'], hashlib.sha256(arm).hexdigest())
        with tempfile.TemporaryDirectory() as directory, self.assertRaises(ValueError):
            managed.verdict(supplied(Path(directory)), 'aarch64-unknown-linux-gnu')

    def test_another_platform_a_failed_build_a_failed_check_and_changed_bytes_are_refused(self):
        for case in ({'platform': 'linux/arm64'}, {'state': 'failed'}, {'passed': False}, {'binary': ELF + b'x'}):
            with self.subTest(case), tempfile.TemporaryDirectory() as directory:
                with self.assertRaises(ValueError):
                    managed.verdict(supplied(Path(directory), **case))


class SandboxAgent(unittest.TestCase):
    def build(self, verdict):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        root = Path(directory.name)
        agent = root / 'agent'
        (agent / 'sandbox/app').mkdir(parents=True)
        (agent / 'sandbox/contract').write_text('1\n')
        (agent / 'sandbox/entry.sh').write_text('#!/bin/sh\n')
        (agent / 'sandbox/app/README.md').write_text('app\n')
        for role in ('delivery', 'discovery'):
            for name in ('compile', 'discovery'):
                (root / role / name).mkdir(parents=True)
                (root / role / name / 'definition').write_text(role + name)
        (root / 'system-agent').write_bytes(ELF)
        bundle.build(root / 'system-agent', agent, root / 'delivery', root / 'discovery',
                     'openai', 'model', root / 'out', verdict)
        bundle.verify(root / 'out')
        with tarfile.open(fileobj=io.BytesIO((root / 'out/agent.tar.gz').read_bytes()), mode='r:gz') as tar:
            return {member.name: member for member in tar.getmembers() if member.isfile()}

    def test_the_bundle_carries_the_executable_and_its_license_only_when_given(self):
        self.assertFalse({'bin/oss-verdict', 'licenses/oss-verdict/LICENSE'} & set(self.build(None)))
        with tempfile.TemporaryDirectory() as directory:
            members = self.build(supplied(Path(directory)) / 'oss-verdict/artifacts')
        self.assertEqual(members['bin/oss-verdict'].mode, 0o555)
        self.assertEqual(members['licenses/oss-verdict/LICENSE'].mode, 0o444)

    def test_an_input_without_its_license_is_refused(self):
        with tempfile.TemporaryDirectory() as directory:
            artifacts = supplied(Path(directory)) / 'oss-verdict/artifacts'
            (artifacts / 'LICENSE').unlink()
            with self.assertRaises(ValueError):
                self.build(artifacts)


class MacSandboxAgentRecipe(unittest.TestCase):
    """The Mac sandbox agent is the agent's own build, so it rebuilds whenever the agent does."""

    def test_mac_workspace_starts_without_a_hosted_model_identity(self):
        mac = load('mac_sandbox', ROOT / '.dagger/src/system_build/mac_sandbox.py')
        local = dict(EXECUTION_PROFILE='local', SANDBOX_BACKEND='process', MODEL_PROVIDER='chatgpt',
                     MODEL_ID='gpt-6.1-sol', CONTEXT_WINDOW_TOKENS='32768')
        self.assertEqual(mac.local_model(json.dumps(local)),
                         "SYSTEM_AGENT_MODEL_PROVIDER='chatgpt'\nSYSTEM_AGENT_MODEL_ID='gpt-6.1-sol'\n")
        for change in (dict(EXECUTION_PROFILE='studio', SANDBOX_BACKEND='openshell', MODEL_PROVIDER='vertex'),
                       dict(MODEL_PROVIDER='vertex'), dict(MODEL_PROVIDER='bedrock'),
                       dict(SANDBOX_BACKEND='openshell'), dict(EXECUTION_PROFILE='studio')):
            with self.subTest(change=change), self.assertRaisesRegex(ValueError, 'local model'):
                mac.local_model(json.dumps(dict(local, **change)))

    def test_it_is_built_from_every_source_the_agent_is(self):
        agent = json.loads((ROOT / '.dagger/agent.json').read_text())
        mac = json.loads((ROOT / '.dagger/sandbox-agent-darwin.json').read_text())
        self.assertEqual(set(mac['source_paths']) - {'.dagger/sandbox-agent-darwin.json'},
                         set(agent['source_paths']) - {'.dagger/agent.json'})
        self.assertEqual(mac['source_inputs'], agent['source_inputs'])
        self.assertEqual(mac['build'], 'build-sandbox-agent')


if __name__ == '__main__':
    unittest.main()
