#!/usr/bin/env python3
"""Focused authored-source inventory contract checks; no native build or model."""
import hashlib
import pathlib
import shutil
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True
import native_package as package

FIXTURE = "evals/fixtures/synthetic_oauth_provider.py"


class AuthoredSourceInventoryTests(unittest.TestCase):
    def minimal_source(self, root):
        for name in package.SOURCE_FILES:
            (root / name).write_text("synthetic source\n")
        fixture = root / FIXTURE
        fixture.parent.mkdir(parents=True)
        fixture.write_text("# synthetic qualification fixture\n")
        return fixture

    def test_fixture_is_hashed_and_verified_in_copied_snapshot(self):
        root = pathlib.Path(__file__).resolve().parent.parent
        original = package.source_files(root)
        self.assertIn(FIXTURE, original)
        with tempfile.TemporaryDirectory(prefix="native-source-inventory-") as temporary:
            snapshot = pathlib.Path(temporary)
            for name in original:
                target = snapshot / name
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(root / name, target)
            self.assertEqual(package.source_files(snapshot, generated=True), original)
            before = package.source_digest(original)
            with (snapshot / FIXTURE).open("a") as fixture:
                fixture.write("\n# changed synthetic fixture\n")
            changed = package.source_files(snapshot, generated=True)
            self.assertNotEqual(changed[FIXTURE], original[FIXTURE])
            self.assertNotEqual(package.source_digest(changed), before)

    def test_unlisted_python_remains_rejected_by_both_inventory_modes(self):
        for name in ("evals/fixtures/other_provider.py", "src/synthetic_oauth_provider.py"):
            with self.subTest(name=name), tempfile.TemporaryDirectory() as temporary:
                root = pathlib.Path(temporary)
                self.minimal_source(root)
                unknown = root / name
                unknown.parent.mkdir(parents=True, exist_ok=True)
                unknown.write_text("# unlisted source\n")
                for generated in (False, True):
                    with self.assertRaisesRegex(ValueError, "Unrecognized authored source"):
                        package.source_files(root, generated=generated)

    def test_private_state_and_fixture_symlinks_remain_rejected(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            fixture = self.minimal_source(root)
            private = root / "evals/private/state.rs"
            private.parent.mkdir()
            private.write_text("synthetic private state\n")
            with self.assertRaisesRegex(ValueError, "Private state"):
                package.source_files(root)
            private.unlink()
            fixture.unlink()
            fixture.symlink_to(root / "build.rs")
            with self.assertRaisesRegex(ValueError, "symlinks"):
                package.source_files(root)


class PrivateRuntimePathTests(unittest.TestCase):
    def test_rejects_sibling_apps_and_symlinked_checkout_paths(self):
        with tempfile.TemporaryDirectory() as temporary:
            base = pathlib.Path(temporary).resolve()
            checkout = base / "system"
            checkout.mkdir()
            (checkout / ".git").write_text("gitdir: synthetic-worktree\n")
            helper = checkout / "apps/agent/scripts/native_package.py"
            helper.parent.mkdir(parents=True)
            helper.touch()
            installed = base / "installed"
            installed.mkdir()
            alias = base / "alias"
            alias.symlink_to(checkout, target_is_directory=True)
            for private in (checkout / "apps/studio/state", alias / "apps/cli/database.sqlite"):
                with self.subTest(path=private), self.assertRaisesRegex(ValueError, "outside checkout"):
                    package.validate_private_path(private, installed, helper)
            package.validate_private_path(base / "state", installed, helper)

    def test_rejects_install_alias_and_relative_paths_without_checkout(self):
        with tempfile.TemporaryDirectory() as temporary:
            base = pathlib.Path(temporary).resolve()
            installed = base / "installed"
            installed.mkdir()
            helper = installed / "bin/native_package.py"
            alias = base / "alias"
            alias.symlink_to(installed, target_is_directory=True)
            for private in (installed / "state", alias / "state", pathlib.Path("relative")):
                with self.subTest(path=private), self.assertRaises(ValueError):
                    package.validate_private_path(private, installed, helper)
            package.validate_private_path(base / "state", installed, helper)


class NativeDeploymentIdentityTests(unittest.TestCase):
    def test_tuara_cli_defaults_to_the_exact_argon_model_before_building(self):
        from unittest.mock import patch
        with patch.object(sys, "argv", ["native_package.py", "build", "--model-provider", "tuara"]):
            with patch.object(package, "build") as build:
                package.main()
                self.assertEqual(build.call_args.args[0].model_id, "google/gemini-4-argon")

    def test_tuara_model_identifiers_preserve_provider_and_reject_url_or_path_inputs(self):
        self.assertTrue(package.valid_model_id("google/gemini-4-argon", "tuara"))
        self.assertTrue(package.valid_model_id("model-ticker", "tuara"))
        self.assertFalse(package.valid_model_id("google/gemini-4-argon", "openai"))
        for value in ("/model", "google/", "google//model", "../model", "google/../model", "https://host/model", "model\nsecret"):
            self.assertFalse(package.valid_model_id(value, "tuara"), value)

    def test_tuara_smoke_uses_synthetic_owning_credentials_only(self):
        import package_smoke
        with tempfile.TemporaryDirectory() as temporary:
            env = package_smoke.launch_environment(pathlib.Path(temporary), {
                "application":{"revision":"source:fixture"},
                "build":{"execution":{"modelProvider":"tuara"}}})
            self.assertIn("FOUNDRY_TUARA_API_KEY", env)
            self.assertNotIn("OPENAI_API_KEY", env)
            self.assertNotIn("SYSTEM_AGENT_CHATGPT_ACCESS_FILE", env)

    def test_compiled_backend_is_frozen_and_legacy_packages_remain_docker(self):
        execution = {"profile":"foundry", "modelProvider":"chatgpt", "modelId":"gpt-5.4", "contextWindowTokens":128000}
        self.assertEqual(package.execution_environment(execution)["SYSTEM_AGENT_SANDBOX_BACKEND"], "docker")
        self.assertEqual(package.execution_environment({**execution, "sandboxBackend":"process"})["SYSTEM_AGENT_SANDBOX_BACKEND"], "process")
        self.assertEqual(package.execution_environment({**execution, "sandboxBackend":"ax"})["SYSTEM_AGENT_SANDBOX_BACKEND"], "ax")

    def test_package_identity_selects_sdk_source_graph_not_compiled_manifest(self):
        metadata = {"compile":{"manifest":{"sha256":"a" * 64}},
                    "discovery":{"sourceGraphHash":"b" * 64}}
        binary = "c" * 64
        expected = "build:" + hashlib.sha256(("b" * 64 + ":" + binary).encode()).hexdigest()[:32]
        self.assertEqual(package.compiler_deployment_identity(metadata, binary), expected)
        self.assertNotEqual(expected, package.deployment_identity("a" * 64, binary))

    def test_exec_changes_to_private_snapshot_before_starting_sdk(self):
        from unittest.mock import patch
        with tempfile.TemporaryDirectory() as temporary:
            base = pathlib.Path(temporary).resolve()
            root = base / "immutable-install"
            app = base / "private-state/app"
            root.mkdir()
            app.mkdir(parents=True)
            previous = pathlib.Path.cwd()
            observed = []
            try:
                with patch.object(package.os, "execve", side_effect=lambda *args: observed.append((pathlib.Path.cwd(), args))):
                    package.exec_native(root, app, ["--port", "12345"], {"SYNTHETIC":"yes"})
            finally:
                package.os.chdir(previous)
            self.assertEqual(observed, [(app, (root / "bin/system-agent",
                [str(root / "bin/system-agent"), "serve", "--port", "12345", "--app-root", str(app)],
                {"SYNTHETIC":"yes"}))])

    def test_startup_proves_actual_sdk_identity_and_rejects_the_old_formula(self):
        import package_smoke
        graph, compiled, binary = "b" * 64, "a" * 64, "c" * 64
        actual = package.deployment_identity(graph, binary)
        previous_wrong = package.deployment_identity(compiled, binary)
        with tempfile.TemporaryDirectory() as temporary:
            log = pathlib.Path(temporary) / "startup.private.log"
            log.write_text("adam serve: deployment " + actual + " on 127.0.0.1:12345 (app root synthetic)\n")
            self.assertEqual(package_smoke.started_deployment(log, actual), actual)
            with self.assertRaisesRegex(AssertionError, "Native deployment identity"):
                package_smoke.started_deployment(log, previous_wrong)
            log.write_text("Listening without deployment proof\n")
            with self.assertRaisesRegex(AssertionError, "Native deployment identity"):
                package_smoke.started_deployment(log, actual)


if __name__ == "__main__":
    unittest.main()
