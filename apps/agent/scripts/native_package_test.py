#!/usr/bin/env python3
"""Authored-source contracts and an explicit isolated native build gate; no model."""
import contextlib
import hashlib
import json
import os
import pathlib
import re
import shutil
import sys
import tarfile
import tempfile
import tomllib
import unittest
from unittest.mock import patch

sys.dont_write_bytecode = True
import native_package as package
import package_smoke

FIXTURE = "evals/fixtures/synthetic_oauth_provider.py"


class BuildEnvironmentTests(unittest.TestCase):
    def test_archive_strips_only_inherited_directory_setgid(self):
        for kind, expected in ((tarfile.DIRTYPE, 0o755), (tarfile.REGTYPE, 0o2755)):
            member = tarfile.TarInfo("entry")
            member.type, member.mode = kind, 0o2755
            self.assertEqual(package.archive_member(member).mode, expected)

    def test_compiler_cache_settings_survive_without_provider_credentials(self):
        with patch.dict(os.environ, {"SCCACHE_DIR": "/private/cache", "SCCACHE_CACHE_SIZE": "4G", "HTTPS_PROXY": "http://build-proxy:3128", "OPENAI_API_KEY": "not-a-build-input"}):
            env = package.clean_environment()
        self.assertEqual(env["SCCACHE_DIR"], "/private/cache")
        self.assertEqual(env["SCCACHE_CACHE_SIZE"], "4G")
        self.assertEqual(env["HTTPS_PROXY"], "http://build-proxy:3128")
        self.assertNotIn("OPENAI_API_KEY", env)


class LaunchVerificationCostTests(unittest.TestCase):
    def test_a_file_is_hashed_once_until_it_changes(self):
        with tempfile.TemporaryDirectory() as directory:
            path = pathlib.Path(directory) / "payload"
            path.write_bytes(b"first")
            first = package.digest(path)
            with patch.object(pathlib.Path, "open", side_effect=AssertionError("read twice")):
                self.assertEqual(package.digest(path), first)
            path.write_bytes(b"second!")
            self.assertEqual(package.digest(path), hashlib.sha256(b"second!").hexdigest())

    def test_a_launch_checks_the_sandbox_archive_record_without_unpacking_it(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            (root / "sandbox").mkdir()
            (root / "sandbox/agent.tar.gz").write_bytes(b"not an archive")
            sha = package.digest(root / "sandbox/agent.tar.gz")
            record = {"schemaVersion": 1, "contract": 1, "digest": "0" * 64,
                      "archive": {"name": "agent.tar.gz", "sha256": sha, "bytes": 14}}
            (root / "sandbox/agent.json").write_text(package.json.dumps(record))
            manifest = {"files": {"sandbox/agent.tar.gz": sha, "sandbox/agent.json": "0" * 64},
                        "platform": {"os": "Linux"}, "artifacts": {"binarySha256": "0" * 64}}
            package.verify_sandbox(root, manifest, executable=False)
            with self.assertRaises(Exception):
                package.verify_sandbox(root, manifest)
            record["archive"]["sha256"] = "1" * 64
            (root / "sandbox/agent.json").write_text(package.json.dumps(record))
            with self.assertRaisesRegex(ValueError, "disagrees with its archive"):
                package.verify_sandbox(root, manifest, executable=False)


class SealedPackageTests(unittest.TestCase):
    """A sealed image package is not read again at launch; anything else is."""

    def package(self, directory):
        root = pathlib.Path(directory) / "system-native"
        (root / "bin").mkdir(parents=True)
        (root / "bin/system-agent").write_bytes(b"executable")
        (root / "manifest.json").write_text(package.json.dumps(
            {"files": {"bin/system-agent": hashlib.sha256(b"executable").hexdigest()}}))
        seal = root.with_name("system-native.seal")
        seal.write_text(package.digest(root / "manifest.json") + "\n")
        return root, seal

    def reads(self, root, **options):
        """Whether the seal was accepted, and whether the executable was then read."""
        package._DIGESTS.clear()
        sealed = package.adopt_seal(root, **options)
        with patch.object(pathlib.Path, "open", side_effect=AssertionError("read")):
            try:
                package.digest(root / "bin/system-agent")
            except AssertionError:
                return sealed, True
        return sealed, False

    def image(self):
        """Stands for the release image: root owns everything, the root is read-only."""
        stack = contextlib.ExitStack()
        stack.enter_context(patch.object(package, "unwritable", return_value=True))
        stack.enter_context(patch.object(package, "read_only", return_value=True))
        return stack

    def test_a_sealed_package_this_process_cannot_write_is_not_read(self):
        with tempfile.TemporaryDirectory() as directory, self.image():
            root, _ = self.package(directory)
            self.assertEqual(self.reads(root), (True, False))
            self.assertEqual(package.digest(root / "bin/system-agent"), hashlib.sha256(b"executable").hexdigest())

    def test_a_package_without_a_seal_or_with_another_manifests_seal_is_read(self):
        with tempfile.TemporaryDirectory() as directory, self.image():
            root, seal = self.package(directory)
            for content in ("0" * 64 + "\n", "", "x" * 200):
                seal.write_text(content)
                self.assertEqual(self.reads(root), (False, True), content[:8])
            seal.unlink()
            self.assertEqual(self.reads(root), (False, True))
            seal.symlink_to(root / "manifest.json")
            self.assertEqual(self.reads(root), (False, True))

    def test_a_package_this_process_could_have_written_is_read(self):
        with tempfile.TemporaryDirectory() as directory, patch.object(package, "read_only", return_value=True):
            root, seal = self.package(directory)
            # The files of this test belong to the user that runs it.
            self.assertFalse(package.unwritable(seal.lstat()))
            self.assertEqual(self.reads(root), (False, True))
            for writable in (root / "bin/system-agent", root / "bin", root, root / "manifest.json", seal):
                inode = writable.lstat().st_ino
                with patch.object(package, "unwritable", side_effect=lambda status: status.st_ino != inode):
                    self.assertEqual(self.reads(root), (False, True), writable)

    def test_a_package_on_a_writable_file_system_is_read_except_by_the_image_build(self):
        with tempfile.TemporaryDirectory() as directory, patch.object(package, "unwritable", return_value=True):
            root, _ = self.package(directory)
            with patch.object(package, "read_only", return_value=False):
                self.assertEqual(self.reads(root), (False, True))
                self.assertEqual(self.reads(root, mounted_read_only=False), (True, False))
            # The directory of this test is writable, and the real check says so.
            self.assertFalse(package.read_only(root))

    def test_only_a_file_of_root_that_others_cannot_write_counts(self):
        status = lambda uid, mode: os.stat_result((mode, 1, 1, 1, uid, 0, 1, 0, 0, 0))
        with patch.object(os, "geteuid", return_value=10001):
            self.assertTrue(package.unwritable(status(0, 0o100644)))
            self.assertFalse(package.unwritable(status(0, 0o100664)))
            self.assertFalse(package.unwritable(status(0, 0o100646)))
            self.assertFalse(package.unwritable(status(10001, 0o100644)))
        with patch.object(os, "geteuid", return_value=0):
            self.assertFalse(package.unwritable(status(0, 0o100644)))

    def test_a_changed_sealed_file_is_read_again(self):
        with tempfile.TemporaryDirectory() as directory, self.image():
            root, _ = self.package(directory)
            package._DIGESTS.clear()
            self.assertTrue(package.adopt_seal(root))
            (root / "bin/system-agent").write_bytes(b"another executable")
            self.assertEqual(package.digest(root / "bin/system-agent"), hashlib.sha256(b"another executable").hexdigest())

    def test_a_file_the_manifest_does_not_list_is_still_read(self):
        with tempfile.TemporaryDirectory() as directory, self.image():
            root, _ = self.package(directory)
            (root / "bin/extra").write_bytes(b"unlisted")
            package._DIGESTS.clear()
            self.assertTrue(package.adopt_seal(root))
            self.assertEqual(package.inventory(root)["bin/extra"], hashlib.sha256(b"unlisted").hexdigest())
            self.assertNotEqual(package.inventory(root), package.read_json(root / "manifest.json")["files"])

    def test_a_manifest_never_supplies_its_own_hash_and_a_malformed_one_is_not_a_seal(self):
        with tempfile.TemporaryDirectory() as directory, self.image():
            root, seal = self.package(directory)
            for manifest in ({"files": {"bin/system-agent": "1" * 64, "manifest.json": "0" * 64}},
                             {"files": {"../outside": "0" * 64}}, {"files": {"bin/system-agent": "short"}},
                             {"files": {"bin/missing": "0" * 64}}, {"files": []}, {"files": {}}, {}, []):
                (root / "manifest.json").write_text(package.json.dumps(manifest))
                real = hashlib.sha256((root / "manifest.json").read_bytes()).hexdigest()
                seal.write_text(real + "\n")
                package._DIGESTS.clear()
                self.assertFalse(package.adopt_seal(root), manifest)
                self.assertEqual(package.digest(root / "manifest.json"), real)
            (root / "manifest.json").write_text("not json")
            seal.write_text(hashlib.sha256(b"not json").hexdigest())
            self.assertFalse(package.adopt_seal(root))


class LauncherStopRequestTests(unittest.TestCase):
    def test_a_stop_request_during_launch_ends_the_launcher_at_the_next_step(self):
        import signal
        previous = signal.getsignal(signal.SIGTERM)
        try:
            stop = package.StopRequest()
            stop.exit_if_requested()
            os.kill(os.getpid(), signal.SIGTERM)
            with self.assertRaises(SystemExit) as stopped:
                stop.exit_if_requested()
            self.assertEqual(stopped.exception.code, 143)
            # A request recorded before the launch began (first lines of the script).
            with patch.object(package, "_EARLY_STOP", [True]), self.assertRaises(SystemExit):
                package.StopRequest().exit_if_requested()
        finally:
            signal.signal(signal.SIGTERM, previous)


class VertexExecutionIdentityTests(unittest.TestCase):
    def execution(self, **changes):
        return {"sandboxBackend": "openshell", "profile": "studio",
                "modelProvider": "vertex", "modelId": "gemini-4-hydrogen",
                "contextWindowTokens": 32000, **changes}

    def test_vertex_package_freezes_provider_model_and_openshell_backend(self):
        for model in package.VERTEX_MODELS:
            self.assertTrue(package.valid_execution(self.execution(modelId=model)))
        env = package.execution_environment(self.execution())
        self.assertEqual(env["SYSTEM_AGENT_MODEL_PROVIDER"], "vertex")
        self.assertEqual(env["SYSTEM_AGENT_SANDBOX_BACKEND"], "openshell")
        self.assertNotIn("GOOGLE_VERTEX_ACCESS_TOKEN", env)
        for change in [{"sandboxBackend": "process"}, {"sandboxBackend": "ax"},
                       {"sandboxBackend": "docker"}, {"profile": "local"},
                       {"modelId": "google/gemini-4-argon"}, {"modelId": "gemini-other"}]:
            with self.subTest(change=change):
                self.assertFalse(package.valid_execution(self.execution(**change)))

    def test_persisted_studio_profile_and_owner_config_remain_readable(self):
        import json
        self.assertTrue(package.valid_execution(self.execution(profile="studio")))
        manifest = {"application": {"revision": "source:test"}}
        old = json.dumps({"tenant": {"applicationId": package.APPLICATION, "revision": "source:test"}})
        package.validate_owner_routes(manifest, {"ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON": old})
        with self.assertRaises(ValueError):
            package.validate_owner_routes(manifest, {"ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON": "{}"})

    def test_legacy_package_execution_identity_is_unchanged(self):
        for provider in ["openai", "anthropic", "chatgpt", "openrouter", "tuara"]:
            self.assertTrue(package.valid_execution(self.execution(
                sandboxBackend="process", profile="local", modelProvider=provider,
                modelId="google/gemini-4-argon" if provider in ("openrouter", "tuara") else "model-1")))

    def test_vertex_cli_selects_the_exact_qualified_default_model(self):
        with patch.object(sys, "argv", ["native_package.py", "build", "--sandbox-backend", "openshell", "--model-provider", "vertex"]), patch.object(package, "build") as build:
            package.main()
        args = build.call_args.args[0]
        self.assertEqual(args.model_id, "gemini-4-hydrogen")
        self.assertEqual(args.execution_profile, "studio")


    def test_launch_uses_packaged_model_and_rejects_other_execution_mismatches(self):
        import argparse
        with tempfile.TemporaryDirectory() as temporary, contextlib.ExitStack() as stack:
            root = pathlib.Path(temporary).resolve()
            execution = self.execution()
            manifest = {"application": {"revision": "source:fixture"},
                        "platform": {"os": package.platform.system(), "architecture": package.platform.machine()},
                        "build": {"execution": execution}, "artifacts": {"nativeDeploymentId": "build:fixture"}}
            env = {**package.execution_environment(execution),
                   "SYSTEM_AGENT_MODEL_ID": "gemini-4-argon",
                   "SYSTEM_AGENT_STATE_DIR": str(root / "state"),
                   "SYSTEM_OBSERVATION_SPOOL": str(root / "spool"),
                   "ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON": package.json.dumps({
                       "tenant": {"applicationId": package.APPLICATION, "revision": "source:fixture"}})}
            args = argparse.Namespace(package=str(root / "package"), manifest_sha256=None, arguments=[])
            stack.enter_context(patch.object(package, "StopRequest"))
            stack.enter_context(patch.object(package, "adopt_seal"))
            stack.enter_context(patch.object(package, "verify", return_value=manifest))
            stack.enter_context(patch.object(package, "runtime_snapshot", return_value=root / "state/app"))
            native = stack.enter_context(patch.object(package, "exec_native"))
            with patch.dict(os.environ, env, clear=True):
                package.launch(args)
            launched = native.call_args.args[3]
            self.assertEqual(launched["SYSTEM_AGENT_MODEL_ID"], "gemini-4-hydrogen")
            for key, value in package.execution_environment(execution).items():
                self.assertEqual(launched[key], value)
            for key, value in {"SYSTEM_AGENT_SANDBOX_BACKEND": "process",
                               "SYSTEM_AGENT_PROFILE": "local",
                               "SYSTEM_AGENT_MODEL_PROVIDER": "openai",
                               "SYSTEM_AGENT_CONTEXT_WINDOW_TOKENS": "4096",
                               "ADAM_SANDBOX": "process"}.items():
                with self.subTest(key=key), patch.dict(os.environ, {**env, key: value}, clear=True):
                    native.reset_mock()
                    with self.assertRaisesRegex(ValueError, "Runtime .* disagrees"):
                        package.launch(args)
                    native.assert_not_called()

            execution.update(modelProvider="bedrock", modelId="us.anthropic.claude-sonnet-4-6")
            router = {**env, "SYSTEM_AGENT_MODEL_PROVIDER": "openrouter",
                      "SYSTEM_AGENT_MODEL_ID": "particle-ai/particle-1",
                      "SYSTEM_AGENT_MODEL_BROKER_URL": "https://model-broker.test",
                      "SYSTEM_AGENT_MODEL_BROKER_CA_FILE": "/etc/platform/ca.crt",
                      "SYSTEM_AGENT_MODEL_BROKER_TOKEN_FILE": "/run/model-broker/token"}
            with patch.dict(os.environ, router, clear=True):
                package.launch(args)
            launched = native.call_args.args[3]
            self.assertEqual(launched["SYSTEM_AGENT_MODEL_PROVIDER"], "openrouter")
            self.assertEqual(launched["SYSTEM_AGENT_MODEL_ID"], "particle-ai/particle-1")
            self.assertNotIn("OPENROUTER_API_KEY", launched)
            for key in ("SYSTEM_AGENT_MODEL_BROKER_URL", "SYSTEM_AGENT_MODEL_BROKER_TOKEN_FILE",
                        "SYSTEM_AGENT_MODEL_BROKER_CA_FILE", "SYSTEM_AGENT_MODEL_ID"):
                with self.subTest(key=key), patch.dict(os.environ, {**router, key: ""}, clear=True):
                    with self.assertRaisesRegex(ValueError, "Runtime execution configuration disagrees"):
                        package.launch(args)

    def test_vertex_startup_smoke_uses_public_binding_without_credential_fixtures(self):
        with tempfile.TemporaryDirectory() as temporary:
            state = pathlib.Path(temporary)
            manifest = {"application": {"revision": "source:fixture"},
                        "build": {"execution": self.execution()}}
            env = package_smoke.launch_environment(state, manifest)
            self.assertEqual(env.get("SYSTEM_AGENT_NATIVE_BUDGETS"), "1")
            self.assertEqual(env.get("SYSTEM_AGENT_VERTEX_PROJECT"), "native-smoke")
            self.assertEqual(env.get("SYSTEM_AGENT_VERTEX_LOCATION"), "global")
            self.assertEqual(env.get("SYSTEM_AGENT_VERTEX_SERVICE_ACCOUNT"),
                             "native-smoke@native-smoke.iam.gserviceaccount.com")
            self.assertIn("SYSTEM_CALLBACK_SIGNING_KEY", env)
            self.assertIn("SYSTEM_SESSION_VERIFY_KEY", env)
            self.assertNotIn("ADAM_STUDIO_SERVICE_SECRET", env)
            self.assertFalse(list(state.iterdir()))
            for key in ("SYSTEM_AGENT_CHATGPT_ACCESS_FILE", "GOOGLE_APPLICATION_CREDENTIALS",
                        "GOOGLE_VERTEX_ACCESS_TOKEN", "STUDIO_TUARA_API_KEY", "OPENROUTER_API_KEY", "TUARA_API_KEY"):
                self.assertNotIn(key, env)


class BedrockExecutionIdentityTests(unittest.TestCase):
    def test_sandbox_keeps_the_owners_brokered_particle_selection_only(self):
        import subprocess
        entry = (pathlib.Path(__file__).resolve().parents[1] / "sandbox/entry.sh").read_text()
        select = entry[entry.index("relay_particle=0"):entry.index("SYSTEM_AGENT_SANDBOX_BACKEND=process")]
        with tempfile.TemporaryDirectory() as bundle:
            (pathlib.Path(bundle) / "model.env").write_text(
                "SYSTEM_AGENT_MODEL_PROVIDER=bedrock\nSYSTEM_AGENT_MODEL_ID=packaged\n")
            for relay, model, expected in (("1", "particle-ai/particle-1", "openrouter particle-ai/particle-1"),
                                           ("0", "particle-ai/particle-1", "bedrock packaged"),
                                           ("1", "other/model", "bedrock packaged")):
                env = {"bundle": bundle, "SYSTEM_AGENT_MODEL_BROKER_RELAY": relay,
                       "SYSTEM_AGENT_MODEL_PROVIDER": "openrouter", "SYSTEM_AGENT_MODEL_ID": model}
                launched = subprocess.check_output(
                    ["/bin/sh", "-eu", "-c", select + 'echo "$SYSTEM_AGENT_MODEL_PROVIDER $SYSTEM_AGENT_MODEL_ID"'],
                    env=env, text=True)
                self.assertEqual(launched.strip(), expected)

    def test_bedrock_package_keeps_the_exact_profile_and_needs_no_build_credential(self):
        model = "us.anthropic.claude-sonnet-4-6"
        execution = {"sandboxBackend": "openshell", "profile": "studio",
                     "modelProvider": "bedrock", "modelId": model,
                     "contextWindowTokens": 32000}
        self.assertTrue(package.valid_execution(execution))
        env = package.execution_environment(execution)
        self.assertEqual(env["SYSTEM_AGENT_MODEL_PROVIDER"], "bedrock")
        self.assertEqual(env["SYSTEM_AGENT_MODEL_ID"], model)
        self.assertEqual(set(env), {"SYSTEM_AGENT_SANDBOX_BACKEND", "SYSTEM_AGENT_PROFILE",
                                   "SYSTEM_AGENT_MODEL_PROVIDER", "SYSTEM_AGENT_MODEL_ID",
                                   "SYSTEM_AGENT_CONTEXT_WINDOW_TOKENS"})
        with patch.object(sys, "argv", ["native_package.py", "build", "--sandbox-backend", "openshell",
                "--model-provider", "bedrock", "--model-id", model]), patch.object(package, "build") as build:
            package.main()
        self.assertEqual(build.call_args.args[0].model_id, model)
        for invalid in ("../model", "other/model", "https://example.com/model", "model\nother"):
            with self.subTest(invalid=invalid):
                self.assertFalse(package.valid_execution({**execution, "modelId": invalid}))



class AuthoredSourceInventoryTests(unittest.TestCase):
    def minimal_source(self, root):
        for name in package.SOURCE_FILES:
            (root / name).write_text("synthetic source\n")
        fixture = root / FIXTURE
        fixture.parent.mkdir(parents=True)
        fixture.write_text("# synthetic qualification fixture\n")
        kit = root / package.KIT_FILE
        kit.parent.mkdir(parents=True)
        kit.write_text("# synthetic thread-writing rules\n")
        return fixture

    def test_fixture_is_hashed_and_verified_in_copied_snapshot(self):
        root = pathlib.Path(__file__).resolve().parent.parent
        original = package.source_files(root)
        self.assertIn(FIXTURE, original)
        self.assertIn("LICENSE", original)
        self.assertIn("delivery/agent.rs", original)
        self.assertIn("delivery/tools/delivery.rs", original)
        with tempfile.TemporaryDirectory(prefix="native-source-inventory-") as temporary:
            snapshot = pathlib.Path(temporary)
            package.stage_source(root, snapshot / "app", original)
            snapshot = snapshot / "app"
            self.assertEqual(package.source_files(snapshot, generated=True), original)
            before = package.source_digest(original)
            with (snapshot / FIXTURE).open("a") as fixture:
                fixture.write("\n# changed synthetic fixture\n")
            changed = package.source_files(snapshot, generated=True)
            self.assertNotEqual(changed[FIXTURE], original[FIXTURE])
            self.assertNotEqual(package.source_digest(changed), before)

    def test_delivery_compiler_output_does_not_enter_authored_source(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            self.minimal_source(root)
            output = root / "delivery/.adam/compile/manifest.json"
            output.parent.mkdir(parents=True)
            output.write_text("{}")
            self.assertNotIn("delivery/.adam/compile/manifest.json", package.source_files(root))

    def test_kit_thread_writing_rules_are_packaged_from_the_kit(self):
        root = pathlib.Path(__file__).resolve().parent.parent
        original = package.source_files(root)
        kit = root.parent / package.KIT_CHECKOUT
        self.assertEqual(original[package.KIT_FILE], package.digest(kit))
        with tempfile.TemporaryDirectory(prefix="native-kit-") as temporary:
            app = pathlib.Path(temporary) / "app"
            package.stage_source(root, app, original)
            self.assertEqual((app / package.KIT_FILE).read_bytes(), kit.read_bytes())
            self.assertEqual(package.source_files(app, generated=True), original)

    def test_shared_identity_is_packaged_hashed_and_available_to_cargo(self):
        root = pathlib.Path(__file__).resolve().parent.parent
        original = package.source_files(root)
        key = package.IDENTITY_PREFIX + "src/lib.rs"
        self.assertIn(key, original)
        with tempfile.TemporaryDirectory() as temporary:
            app = pathlib.Path(temporary) / "release/app"
            package.stage_source(root, app, original)
            package.stage_build_dependencies(app)
            # Cargo resolves dev-dependencies even for a release build. Check the
            # real isolated layout before any Cargo fetch or compilation, including
            # target-specific dependencies and local patches in staged manifests.
            stage = pathlib.Path(temporary).resolve()
            for manifest in stage.rglob("Cargo.toml"):
                data = tomllib.loads(manifest.read_text())
                scopes = [data, data.get("workspace", {}), *data.get("target", {}).values()]
                tables = [scope.get(kind, {}) for scope in scopes
                          for kind in ("dependencies", "dev-dependencies", "build-dependencies")]
                tables.extend(data.get("patch", {}).values())
                tables.append(data.get("replace", {}))
                for table in tables:
                    for name, spec in table.items():
                        if isinstance(spec, dict) and "path" in spec:
                            target = (manifest.parent / spec["path"] / "Cargo.toml").resolve()
                            self.assertTrue(target.is_relative_to(stage) and target.is_file(),
                                            f"{manifest.relative_to(stage)}: {name} path {spec['path']!r} "
                                            "is absent from native staging. Remove the dependency or "
                                            "include it in stage_build_dependencies.")
            dependency = app.parent.parent / "packages/identity/src/lib.rs"
            self.assertEqual(package.digest(dependency), original[key])
            self.assertEqual(package.source_files(app), original)
            with (app / key).open("a") as source:
                source.write("\n// changed shared identity\n")
            self.assertNotEqual(package.source_digest(package.source_files(app)),
                                package.source_digest(original))

    def test_reused_stage_matches_a_fresh_stage_and_keeps_unchanged_mtimes(self):
        root = pathlib.Path(__file__).resolve().parent.parent
        original = package.source_files(root)
        with tempfile.TemporaryDirectory() as temporary:
            fresh = pathlib.Path(temporary) / "fresh/release/app"
            package.stage_source(root, fresh, original)
            package.stage_build_dependencies(fresh)
            reused = pathlib.Path(temporary) / "reused/release/app"
            package.stage_source(root, reused, original, reuse=True)
            package.stage_build_dependencies(reused, reuse=True)
            # Leave the earlier stage as a package does: read-only files, a changed
            # source, a removed source, compiler output and a generated manifest
            # (its build script regenerates it).
            changed, kept = reused / "src/main.rs", reused / "Cargo.toml"
            generated = reused / "extensions/system-shared/extension/_manifest.json"
            generated.write_text("{}\n")
            for path in reused.rglob("*"):
                if path.is_file():
                    path.chmod(0o444)
            changed.chmod(0o644)
            changed.write_text("// stale\n")
            changed.chmod(0o444)
            (reused / "src/removed.rs").write_text("// removed\n")
            (reused / ".adam/compile").mkdir(parents=True)
            (reused / ".adam/compile/stale.json").write_text("{}\n")
            identity = reused.parent.parent / "packages/identity"
            (identity / "src/removed.rs").write_text("// removed\n")
            os.utime(kept, ns=(1_000_000_000, 1_000_000_000))
            package.stage_source(root, reused, original, reuse=True)
            package.stage_build_dependencies(reused, reuse=True)
            self.assertFalse(generated.exists())
            self.assertEqual(package.source_files(reused, generated=True), package.source_files(fresh, generated=True))
            self.assertFalse((reused / ".adam").exists())
            self.assertEqual(kept.stat().st_mtime_ns, 1_000_000_000)
            self.assertEqual(package.digest(changed), original["src/main.rs"])
            listing = lambda base: sorted(p.relative_to(base).as_posix() for p in base.rglob("*"))
            self.assertEqual(listing(identity), listing(fresh.parent.parent / "packages/identity"))
            with self.assertRaises(FileExistsError):
                package.stage_source(root, fresh, original)

    def test_staging_rejects_changes_after_the_authored_inventory(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary) / "source"
            root.mkdir()
            fixture = self.minimal_source(root)
            files = package.source_files(root)
            fixture.write_text("# changed after the inventory\n")
            with self.assertRaisesRegex(ValueError, "changed during staging"):
                package.stage_source(root, pathlib.Path(temporary) / "app", files)

    def test_every_file_the_agent_embeds_is_packaged(self):
        # Foundry, 15 December 2026: src/validation.rs began embedding verdict_sqlite.py
        # with include_str!, the inventory refused it, and every agent build failed.
        root = pathlib.Path(__file__).resolve().parent.parent
        inventory = package.source_files(root)
        embed = re.compile(r'include_(?:str|bytes)!\(\s*"([^"]+)"\s*\)')
        embedded = set()
        for name in package.SOURCE_ROOTS:
            for source in sorted((root / name).rglob("*.rs")):
                for target in embed.findall(source.read_text()):
                    path = (source.parent / target).resolve()
                    # Test-only fixtures elsewhere in the repository are never packaged.
                    if path.is_relative_to(root):
                        embedded.add(path.relative_to(root).as_posix())
        # The reader uses a literal path relative to CARGO_MANIFEST_DIR.
        self.assertIn("src/validation/verdict_sqlite.py", inventory)
        self.assertEqual(sorted(embedded - inventory.keys()), [])
        with tempfile.TemporaryDirectory(prefix="native-embedded-") as temporary:
            snapshot = pathlib.Path(temporary) / "app"
            package.stage_source(root, snapshot, inventory)
            self.assertEqual(package.source_files(snapshot, generated=True), inventory)

    def test_only_a_file_rust_under_src_embeds_is_accepted_there(self):
        def tree(root, rust, asset="src/checks/probe.sql"):
            self.minimal_source(root)
            (root / "src/checks").mkdir(parents=True)
            (root / "src/checks.rs").write_text(rust)
            path = root / asset
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text("select 1;\n")
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            tree(root, 'const PROBE: &str = include_str!("checks/probe.sql");\n')
            files = package.source_files(root)
            self.assertIn("src/checks/probe.sql", files)
            package.stage_source(root, root / "staged", files)
            self.assertEqual(package.source_files(root / "staged", generated=True), files)
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            tree(root, 'const P: &str = include_str!(concat!(\n env!("CARGO_MANIFEST_DIR"),\n "/src/checks/probe.sql"\n));')
            self.assertIn("src/checks/probe.sql", package.source_files(root))
        refused = {
            "other environment": ('include_str!(concat!(env!("OUT_DIR"), "/src/checks/probe.sql"))',
                                  "src/checks/probe.sql"),
            "outside manifest src": ('include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/../evals/probe.py"))',
                                     "evals/probe.py"),
            "named but not embedded": ('// checks/probe.sql\n', "src/checks/probe.sql"),
            "embedded by another name": ('const P: &str = include_str!("checks/other.sql");\n',
                                         "src/checks/probe.sql"),
            "embedded as bytes": ('const P: &[u8] = include_bytes!("checks/probe.sql");\n',
                                  "src/checks/probe.sql"),
            "embedded from outside src": ('const P: &str = include_str!("../evals/probe.py");\n',
                                          "evals/probe.py"),
        }
        for case, (rust, asset) in refused.items():
            with self.subTest(case=case), tempfile.TemporaryDirectory() as temporary:
                root = pathlib.Path(temporary)
                tree(root, rust, asset)
                for generated in (False, True):
                    with self.assertRaisesRegex(ValueError, "Unrecognized authored source"):
                        package.source_files(root, generated=generated)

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

    def test_vendor_sources_and_licenses_are_hashed_but_test_locks_are_not(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            self.minimal_source(root)
            vendor = root / "vendor/example"
            (vendor / "src").mkdir(parents=True)
            (vendor / "src/lib.rs").write_text("// reviewed vendor source\n")
            (vendor / "LICENSE.txt").write_text("license\n")
            (vendor / "Cargo.toml").write_text("[package]\nname='example'\n")
            (vendor / "Cargo.lock").write_text("standalone test lock\n")
            inventory = package.source_files(root)
            self.assertIn("vendor/example/src/lib.rs", inventory)
            self.assertIn("vendor/example/LICENSE.txt", inventory)
            self.assertNotIn("vendor/example/Cargo.lock", inventory)
            (vendor / "credentials.json").write_text("{}")
            with self.assertRaisesRegex(ValueError, "Unrecognized authored source"):
                package.source_files(root)


@unittest.skipUnless(os.environ.get("SYSTEM_AGENT_STAGED_COMPILE_TARGET"),
                     "requires the consumer's already populated Cargo target")
class IsolatedSnapshotCompileTests(unittest.TestCase):
    def test_real_transported_native_source_builds_without_the_repository(self):
        import subprocess
        root = pathlib.Path(__file__).resolve().parent.parent
        target = pathlib.Path(os.environ["SYSTEM_AGENT_STAGED_COMPILE_TARGET"]).resolve()
        with tempfile.TemporaryDirectory(prefix="native-compile-snapshot-") as temporary:
            snapshot = pathlib.Path(temporary).resolve() / "release/app"
            package.stage_source(root, snapshot, package.source_files(root))
            package.stage_build_dependencies(snapshot)
            self.assertFalse((snapshot / ".git").exists())
            self.assertTrue((snapshot.parent.parent / "packages/identity/Cargo.toml").is_file())
            env = {**package.clean_environment(), "CARGO_INCREMENTAL": "0",
                   **package.execution_environment({"sandboxBackend": "openshell", "profile": "studio",
                        "modelProvider": "anthropic", "modelId": "claude-haiku-5-5", "contextWindowTokens": 32768})}
            result = subprocess.run(["cargo", "build", "--locked", "--offline", "--bin", package.APPLICATION,
                                     "--manifest-path", str(snapshot / "Cargo.toml"),
                                     "--target-dir", str(target)], cwd=snapshot, env=env,
                                    capture_output=True, text=True, timeout=600)
            self.assertEqual(result.returncode, 0, result.stderr[-16000:])
            compiled = subprocess.run([str(target / "debug" / package.APPLICATION), "adam-compile", str(snapshot)],
                                      cwd=snapshot, env=env, capture_output=True, text=True, timeout=120)
            self.assertEqual(compiled.returncode, 0, compiled.stderr[-16000:])
            self.assertEqual(package.compiler_identity(snapshot)["generator"]["version"],
                             package.sdk_identity(snapshot)["version"])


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


class AgentRevisionFileTests(unittest.TestCase):
    def test_the_file_names_the_packages_commit_and_older_packages_need_none(self):
        source = {"gitCommit": "a" * 40, "dirty": False}
        self.assertEqual(package.package_revision(source), "a" * 40 + "\n")
        self.assertEqual(package.package_revision({**source, "dirty": True}), "a" * 40 + "-dirty\n")
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            package.verify_revision(root, {"source": source, "files": {}})
            (root / "bin").mkdir()
            (root / package.REVISION).write_text(package.package_revision(source))
            manifest = {"source": source, "files": {package.REVISION: package.digest(root / package.REVISION)}}
            package.verify_revision(root, manifest)
            with self.assertRaisesRegex(ValueError, "disagrees with the package's source commit"):
                package.verify_revision(root, {**manifest, "source": {**source, "gitCommit": "b" * 40}})

    def test_the_agent_reads_the_packaged_file_and_no_sandbox_bundle_holds_it(self):
        # `<executable>.revision`, as extensions/service-lifecycle/src/version.rs reads it.
        self.assertEqual(package.REVISION, "bin/system-agent" + ".revision")
        bundle = (pathlib.Path(package.__file__).parent / "sandbox_bundle.py").read_text()
        self.assertNotIn(".revision", bundle)


class RuntimeSnapshotRevisionTests(unittest.TestCase):
    """Packages that share a binary and compiled graph but not their authored files."""

    @staticmethod
    def packaged(base, name, build_rs):
        root = base / name
        (root / "app/.adam/compile").mkdir(parents=True)
        (root / "app/.adam/discovery").mkdir(parents=True)
        (root / "app/build.rs").write_text(build_rs)
        (root / "app/Cargo.toml").write_text("[package]\n")
        files = {"app/build.rs": package.digest(root / "app/build.rs"),
                 "app/Cargo.toml": package.digest(root / "app/Cargo.toml")}
        packaged = {name[4:]: sha for name, sha in files.items()}
        manifest = {"application": {"revision": "source:" + package.source_digest(packaged)},
                    "artifacts": {"nativeDeploymentId": "build:016240288aaa812b546b64a93214dbf2"},
                    "source": {"packagedFiles": packaged},
                    "files": files}
        return root, manifest

    @staticmethod
    def authored(app, generated=False):
        return {path.relative_to(app).as_posix(): package.digest(path)
                for path in sorted(app.rglob("*")) if path.is_file() and ".adam" not in path.parts}

    def test_an_in_place_update_and_its_rollback_each_start_from_their_own_snapshot(self):
        with tempfile.TemporaryDirectory() as temporary, \
                patch.object(package, "source_files", side_effect=self.authored):
            base = pathlib.Path(temporary).resolve()
            state = base / "state"
            previous = self.packaged(base, "previous", "fn main() {}\n")
            current = self.packaged(base, "current", "fn main() { /* writable */ }\n")
            self.assertEqual(previous[1]["artifacts"], current[1]["artifacts"])
            self.assertNotEqual(previous[1]["application"], current[1]["application"])
            for root, manifest in (previous, current, previous, current):
                app = package.runtime_snapshot(root, state, manifest)
                self.assertEqual((app / "build.rs").read_bytes(), (root / "app/build.rs").read_bytes())
            self.assertEqual(2, len(list((state / "applications").rglob("build.rs"))))

    def test_a_snapshot_changed_after_installation_is_still_refused(self):
        with tempfile.TemporaryDirectory() as temporary, \
                patch.object(package, "source_files", side_effect=self.authored):
            base = pathlib.Path(temporary).resolve()
            root, manifest = self.packaged(base, "current", "fn main() {}\n")
            app = package.runtime_snapshot(root, base / "state", manifest)
            (app / "build.rs").chmod(0o600)
            (app / "build.rs").write_text("fn main() { changed() }\n")
            with self.assertRaisesRegex(ValueError, "Private authored snapshot disagrees"):
                package.runtime_snapshot(root, base / "state", manifest)


class NativeDeploymentIdentityTests(unittest.TestCase):
    def test_owner_may_be_absent_only_in_explicit_unconfigured_mode(self):
        manifest = {"application": {"revision": "source:test"}}
        for env in ({}, {"SYSTEM_SETUP_ONLY": "0"}, {"SYSTEM_SETUP_ONLY": "true"}):
            with self.subTest(env=env), self.assertRaises(ValueError):
                package.validate_owner_routes(manifest, env)
        package.validate_owner_routes(manifest, {"SYSTEM_SETUP_ONLY": "1"})

    def test_setup_never_waives_supplied_owner_identity_validation(self):
        import json
        manifest = {"application": {"revision": "source:test"}}
        for routes in ({}, {"tenant": {"applicationId": "other", "revision": "source:test"}},
                       {"tenant": {"applicationId": package.APPLICATION, "revision": "source:other"}}):
            with self.subTest(routes=routes), self.assertRaises(ValueError):
                package.validate_owner_routes(manifest, {"SYSTEM_SETUP_ONLY": "1",
                    "ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON": json.dumps(routes)})
        package.validate_owner_routes(manifest, {"ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON": json.dumps({
            "tenant": {"applicationId": package.APPLICATION, "revision": "source:test"}})})

    def test_anthropic_cli_accepts_the_native_api_provider(self):
        from unittest.mock import patch
        with patch.object(sys, "argv", ["native_package.py", "build", "--model-provider", "anthropic"]):
            with patch.object(package, "build") as build:
                package.main()
                self.assertEqual(build.call_args.args[0].model_provider, "anthropic")
                self.assertEqual(build.call_args.args[0].model_id, "claude-sonnet-5")

    def test_tuara_cli_defaults_to_the_exact_argon_model_before_building(self):
        from unittest.mock import patch
        with patch.object(sys, "argv", ["native_package.py", "build", "--model-provider", "tuara"]):
            with patch.object(package, "build") as build:
                package.main()
                self.assertEqual(build.call_args.args[0].model_id, "google/gemini-4-argon")

    def test_openrouter_cli_defaults_to_its_namespaced_model(self):
        from unittest.mock import patch
        with patch.object(sys, "argv", ["native_package.py", "build", "--model-provider", "openrouter"]):
            with patch.object(package, "build") as build:
                package.main()
                self.assertEqual(build.call_args.args[0].model_provider, "openrouter")
                self.assertEqual(build.call_args.args[0].model_id, "openai/gpt-oss-120b")

    def test_router_model_identifiers_preserve_provider_and_reject_url_or_path_inputs(self):
        for provider in ("openrouter", "tuara"):
            self.assertTrue(package.valid_model_id("google/gemini-4-argon", provider))
            self.assertTrue(package.valid_model_id("model-ticker", provider))
            for value in ("/model", "google/", "google//model", "../model", "google/../model", "https://host/model", "model\nsecret"):
                self.assertFalse(package.valid_model_id(value, provider), value)
        self.assertFalse(package.valid_model_id("google/gemini-4-argon", "openai"))

    def test_router_smoke_uses_synthetic_owning_credentials_only(self):
        import package_smoke
        with tempfile.TemporaryDirectory() as temporary:
            for provider, key in (("openrouter", "OPENROUTER_API_KEY"), ("tuara", "TUARA_API_KEY")):
                env = package_smoke.launch_environment(pathlib.Path(temporary), {
                    "application":{"revision":"source:fixture"},
                    "build":{"execution":{"modelProvider":provider}}})
                self.assertIn(key, env)
                self.assertNotIn("OPENAI_API_KEY", env)
                self.assertNotIn("STUDIO_TUARA_API_KEY", env)
                self.assertNotIn("SYSTEM_AGENT_CHATGPT_ACCESS_FILE", env)

    def test_compiled_backend_is_frozen_and_legacy_packages_remain_docker(self):
        execution = {"profile":"studio", "modelProvider":"chatgpt", "modelId":"gpt-5.4", "contextWindowTokens":128000}
        self.assertEqual(package.execution_environment(execution)["SYSTEM_AGENT_SANDBOX_BACKEND"], "docker")
        self.assertEqual(package.execution_environment({**execution, "sandboxBackend":"process"})["SYSTEM_AGENT_SANDBOX_BACKEND"], "process")
        self.assertEqual(package.execution_environment({**execution, "sandboxBackend":"ax"})["SYSTEM_AGENT_SANDBOX_BACKEND"], "ax")
        self.assertEqual(package.execution_environment({**execution, "sandboxBackend":"openshell"})["SYSTEM_AGENT_SANDBOX_BACKEND"], "openshell")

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


@unittest.skipUnless(os.environ.get("SYSTEM_AGENT_TEST_BINARY"), "requires explicitly built native Agent binary")
class UnconfiguredProcessTests(unittest.TestCase):
    def test_real_binary_serves_private_health_denies_work_and_stops_on_sigterm(self):
        import json
        import socket
        import subprocess
        import time
        import urllib.error
        import urllib.request
        with tempfile.TemporaryDirectory() as temporary:
            with socket.socket() as probe:
                probe.bind(("127.0.0.1", 0))
                port = probe.getsockname()[1]
            command = [os.environ["SYSTEM_AGENT_TEST_BINARY"], "serve", "--host", "127.0.0.1",
                       "--port", str(port), "--app-root", temporary]
            process = subprocess.Popen(command, cwd=temporary, env={"SYSTEM_SETUP_ONLY": "1", "PATH": os.defpath},
                                       stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
            try:
                deadline = time.monotonic() + 15
                while True:
                    try:
                        with urllib.request.urlopen(f"http://127.0.0.1:{port}/healthz", timeout=1) as response:
                            self.assertEqual(json.load(response)["execution_enabled"], False)
                        break
                    except OSError:
                        self.assertIsNone(process.poll(), "Native setup process exited before readiness")
                        self.assertLess(time.monotonic(), deadline, "Native setup process readiness timed out")
                        time.sleep(0.05)
                request = urllib.request.Request(f"http://127.0.0.1:{port}/api/invoke", data=b"{}",
                                                 headers={"Authorization": "Bearer synthetic-not-an-identity"})
                with self.assertRaises(urllib.error.HTTPError) as rejected:
                    urllib.request.urlopen(request, timeout=2)
                self.assertEqual(rejected.exception.code, 503)
                process.terminate()
                self.assertEqual(process.wait(timeout=5), 0)
                self.assertEqual(list(pathlib.Path(temporary).iterdir()), [])
            finally:
                if process.poll() is None:
                    process.kill()
                    process.wait(timeout=5)
                process.stderr.close()


class ProviderListTests(unittest.TestCase):
    """The packaged provider list is the schema list; native-host-amd64 omits two names."""

    ROOT = pathlib.Path(__file__).resolve().parents[3]

    def schema_providers(self):
        schema = json.loads((self.ROOT / "apps/agent/docs/native-package.schema.json").read_text())
        return schema["properties"]["build"]["properties"]["execution"]["properties"]["modelProvider"]["enum"]

    def test_agent_and_packagers_match_the_native_package_schema(self):
        expected = self.schema_providers()
        execution = (self.ROOT / "apps/agent/src/execution.rs").read_text()
        block = re.search(r"model_providers!\s*\{([^}]+)\}", execution).group(1)
        agent = re.findall(r'=\s*"([a-z]+)"', block)
        package_src = (self.ROOT / "apps/agent/scripts/native_package.py").read_text()
        packaged = re.search(
            r'modelProvider"\) not in \(([^)]+)\)', package_src
        ).group(1)
        packaged = re.findall(r'"([a-z]+)"', packaged)
        managed = (self.ROOT / "scripts/managed-agent.py").read_text()
        managed_list = re.search(
            r"MODEL_PROVIDER'\] in \{([^}]+)\}", managed
        ).group(1)
        managed_list = re.findall(r"'([a-z]+)'", managed_list)
        self.assertEqual(sorted(agent), sorted(expected))
        self.assertEqual(sorted(packaged), sorted(expected))
        self.assertEqual(sorted(managed_list), sorted(expected))

    def test_native_host_amd64_omits_openrouter_and_bedrock(self):
        expected = set(self.schema_providers()) - {"openrouter", "bedrock"}
        host = (self.ROOT / "scripts/native-host-amd64.py").read_text()
        listed = re.search(r"modelProvider'\] in \{([^}]+)\}", host).group(1)
        self.assertEqual(set(re.findall(r"'([a-z]+)'", listed)), expected)


if __name__ == "__main__":
    unittest.main()
