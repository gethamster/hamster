#!/usr/bin/env python3
from pathlib import Path
import re
import subprocess
import unittest

import check_scope

ROOT = Path(__file__).resolve().parent.parent


def jobs(paths, event='pull_request', base='abc'):
    flags = check_scope.classify(paths, event, base)
    return {name for name in check_scope.JOBS if flags[name]}, flags


class CheckScopeTest(unittest.TestCase):
    def test_studio_web_skips_database_and_other_components(self):
        selected, flags = jobs(['apps/studio/web/src/Login.tsx'])
        self.assertEqual(selected, {'studio_runtime'})
        self.assertFalse(flags['release_tools'])
        self.assertTrue(flags['application'])
        self.assertFalse(flags['bridge'])

    def test_studio_server_runs_runtime_and_database(self):
        for path in ('apps/studio/server/src/source/create.rs',
                     'apps/studio/web/chatgpt-view-version'):
            selected, _ = jobs([path, 'apps/studio/web/src/SourceSettings.tsx'])
            self.assertEqual(selected, {'studio_runtime', 'studio_database'})

    def test_studio_migrations_run_database(self):
        selected, _ = jobs(['apps/studio/server/crates/studio-db/migrations/0094_example.sql'])
        self.assertEqual(selected, {'studio_runtime', 'studio_database'})

    def test_identity_deploy_reaches_system_and_macos(self):
        selected, _ = jobs(['apps/studio/deploy/identity/assemble-native.py'])
        self.assertEqual(selected, {'studio_runtime', 'system_runtime', 'native_macos'})

    def test_agent_change_is_agent_only(self):
        selected, _ = jobs(['apps/agent/src/sandbox_owner/boot.rs', 'apps/agent/src/client.rs',
                            'apps/agent/src/preview.rs', 'apps/agent/src/sandbox_owner/mod.rs',
                            'apps/agent/src/system_relay.rs', 'apps/agent/README.md'])
        self.assertEqual(selected, {'agent_runtime'})

    def test_agent_files_studio_pins_read_also_run_studio(self):
        # Studio's tests read the coding session's guide to pin the delivery branch name.
        selected, _ = jobs(['apps/agent/delivery/session.md'])
        self.assertEqual(selected, {'agent_runtime', 'studio_runtime'})

    def test_markdown_the_agent_embeds_or_tests_read_runs_the_agent(self):
        # adam_build::agent() compiles these into the binary; guidance_tests.rs and
        # evals/vocabulary.rs read them.
        for path in ('apps/agent/agent/operating-principles.md',
                     'apps/agent/agent/instructions.md',
                     'apps/agent/agent/native-workflow.md',
                     'apps/agent/agent/skills/product-vocabulary/SKILL.md',
                     'apps/agent/extensions/system-shared/extension/instructions/policy.md'):
            selected, _ = jobs([path])
            self.assertEqual(selected, {'agent_runtime'}, path)

    def test_contributor_agent_files_run_no_job(self):
        selected, flags = jobs(['.agents/skills/hamster-oss/SKILL.md',
                                'apps/studio/agent-kit/README.md',
                                '.claude/settings.json', '.codex/hooks.json'])
        self.assertEqual(selected, set())
        self.assertFalse(flags['application'])

    def test_the_agent_kit_studio_serves_runs_studio(self):
        for path in ('apps/studio/agent-kit/scripts/hooks.py',
                     'apps/studio/agent-kit/claude/plugin/hooks/hooks.json',
                     'apps/studio/agent-kit/skills/hamster-oss/SKILL.md'):
            selected, _ = jobs([path])
            self.assertEqual(selected, {'studio_runtime', 'studio_database'}, path)

    def test_markdown_studio_embeds_runs_studio(self):
        selected, _ = jobs(['apps/studio/server/src/system_mcp/ontology.md'])
        self.assertEqual(selected, {'studio_runtime', 'studio_database'})

    def test_markdown_a_package_test_reads_runs_that_package(self):
        selected, _ = jobs(['packages/sandbox-access/README.md'])
        self.assertEqual(selected, {'sandbox_access'})

    def test_every_markdown_a_rust_file_includes_is_selected(self):
        # Derived from the code: any include_str!/include_bytes! of a .md file must
        # run a job, however the paths above change.
        tracked = subprocess.check_output(
            ['git', 'ls-files', '-z', '*.rs'], cwd=ROOT).decode().split('\0')
        include = re.compile(r'include_(?:str|bytes)!\(\s*"([^"]+\.md)"\s*\)')
        found = 0
        for source in filter(None, tracked):
            for target in include.findall((ROOT / source).read_text(errors='replace')):
                path = (ROOT / source).parent.joinpath(target).resolve().relative_to(ROOT).as_posix()
                found += 1
                self.assertFalse(check_scope.ignored(path), f'{source} includes {path}')
                self.assertTrue(check_scope.affected(path), f'{source} includes {path}')
        self.assertGreater(found, 0)

    def test_agent_extensions_also_run_their_package_jobs(self):
        network, _ = jobs(['apps/agent/extensions/sandbox-network-profile/src/lib.rs'])
        self.assertEqual(network, {'agent_runtime', 'sandbox_access'})
        federation, _ = jobs(['apps/agent/extensions/model-federation/Cargo.lock'])
        self.assertEqual(federation, {'agent_runtime', 'model_broker'})
        export, _ = jobs(['apps/agent/extensions/otlp-export/src/lib.rs'])
        self.assertEqual(export, {'agent_runtime', 'model_broker', 'studio_runtime', 'studio_database', 'system_runtime'})

    def test_agent_files_a_system_test_reads_also_run_it(self):
        for path in check_scope.SYSTEM_PINNED_AGENT_PATHS:
            selected, _ = jobs([path])
            self.assertEqual(selected, {'agent_runtime', 'system_runtime'}, path)
            self.assertTrue((ROOT / path).is_file(), path)
        other, _ = jobs(['apps/agent/src/minion.rs'])
        self.assertEqual(other, {'agent_runtime'})

    def test_profiles_sandbox_access_compiles_in_also_run_it(self):
        for path in check_scope.SANDBOX_ACCESS_PROFILES:
            selected, _ = jobs([path])
            self.assertEqual(selected, {'studio_runtime', 'studio_database', 'sandbox_access'}, path)
            self.assertTrue((ROOT / path).is_file(), path)
        other, _ = jobs(['apps/studio/server/examples/thread-minion/claude-subscription.profile.yaml'])
        self.assertEqual(other, {'studio_runtime', 'studio_database'})

    def test_package_jobs_stay_separate(self):
        sandbox, _ = jobs(['packages/sandbox-access/src/lib.rs'])
        self.assertEqual(sandbox, {'sandbox_access'})
        broker, _ = jobs(['packages/model-broker/Cargo.lock'])
        self.assertEqual(broker, {'model_broker'})
        preview, _ = jobs(['packages/sandbox-preview/src/routes.rs'])
        self.assertEqual(preview, {'system_runtime'})
        bridge, flags = jobs(['delivery/bridge/main.go'])
        self.assertEqual(bridge, {'system_runtime'})
        self.assertTrue(flags['bridge'])

    def test_shared_crates_reach_their_dependents(self):
        relay, _ = jobs(['packages/sandbox-credential-relay/src/lib.rs'])
        self.assertEqual(relay, {'sandbox_access', 'studio_runtime', 'studio_database'})
        identity, _ = jobs(['packages/identity/src/lib.rs'])
        self.assertEqual(identity, {
            'system_runtime', 'native_macos', 'studio_runtime', 'studio_database',
            'agent_runtime', 'sandbox_access',
        })
        authority, _ = jobs(['packages/github-authority/src/lib.rs'])
        self.assertEqual(authority, {
            'system_runtime', 'studio_runtime', 'studio_database', 'sandbox_access',
        })
        provider, _ = jobs(['packages/provider-library/src/lib.rs'])
        self.assertEqual(provider, {
            'system_runtime', 'studio_runtime', 'studio_database', 'sandbox_access',
        })

    def test_root_lock_toolchain_and_workflow_run_everything(self):
        for path in ('Cargo.lock', 'Cargo.toml', '.cargo/config.toml',
                     'rust-toolchain.toml', '.github/workflows/check.yml',
                     'scripts/check_scope.py'):
            selected, flags = jobs([path])
            self.assertEqual(selected, set(check_scope.JOBS), path)
            self.assertFalse(flags['release_tools'])
            self.assertEqual(flags['bridge'], path in check_scope.BRIDGE_SHARED)

    def test_docs_and_other_workflows_skip_application_jobs(self):
        selected, flags = jobs([
            'docs/releases.md',
            'AGENTS.md',
            'apps/studio/docs/source.md',
            'apps/agent/docs/guidance.md',
            'apps/agent/AGENTS.md',
            'apps/agent/vendor/PATCHES.md',
            'apps/studio/server/examples/TEAM_DELIVERY.md',
            '.github/workflows/release-images.yml',
            '.github/actionlint.yaml',
        ])
        self.assertEqual(selected, set())
        self.assertFalse(flags['application'])
        self.assertFalse(flags['release_tools'])
        self.assertFalse(flags['bridge'])

    def test_release_tooling_paths_do_not_imply_every_job(self):
        selected, flags = jobs(['.github/workflows/release-tracks.yml'])
        self.assertEqual(selected, set())
        self.assertTrue(flags['release_tools'])
        selected, flags = jobs(['distribution/tracks.example.json'])
        self.assertEqual(selected, set())
        self.assertTrue(flags['release_tools'])

    def test_release_smoke_script_runs_studio_and_system(self):
        selected, flags = jobs(['scripts/release-public-smoke.test.mjs'])
        self.assertEqual(selected, set())
        self.assertTrue(flags['release_tools'])

    def test_native_scripts_run_macos_and_system(self):
        selected, _ = jobs(['scripts/native-local-darwin-smoke.py'])
        self.assertEqual(selected, {'native_macos', 'system_runtime'})

    def test_unclassified_path_runs_everything(self):
        selected, _ = jobs(['.env.example'])
        self.assertEqual(selected, set(check_scope.JOBS))

    def test_main_push_uses_the_same_filters(self):
        selected, flags = jobs(['apps/studio/web/src/Login.tsx'], event='push')
        self.assertEqual(selected, {'studio_runtime'})
        self.assertFalse(flags['release_tools'])
        selected, flags = jobs(['distribution/tracks.example.json'], event='push')
        self.assertEqual(selected, set())
        self.assertTrue(flags['release_tools'])

    def test_manual_run_executes_every_application_job(self):
        selected, flags = jobs(['docs/releases.md'], event='workflow_dispatch')
        self.assertEqual(selected, set(check_scope.JOBS))
        self.assertFalse(flags['release_tools'])
        self.assertTrue(flags['bridge'])

    def test_missing_base_is_conservative(self):
        selected, flags = jobs(['apps/agent/src/lib.rs'], base='0' * 40)
        self.assertEqual(selected, set(check_scope.JOBS))
        self.assertTrue(flags['bridge'])


if __name__ == '__main__':
    unittest.main()
