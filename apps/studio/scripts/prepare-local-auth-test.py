#!/usr/bin/env python3
"""Isolated local-launcher credential and boundary checks."""
import importlib.util
import os
import subprocess
from pathlib import Path
import tempfile
import unittest

spec = importlib.util.spec_from_file_location("prepare_local_auth", Path(__file__).with_name("prepare-local-auth.py"))
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)


class LocalAuthPreparation(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name).resolve()
        self.config = self.root / "backend.env"
        self.config.write_text("# private test configuration\n")
        self.config.chmod(0o600)
        self.env = {"FOUNDRY_PUBLIC_ORIGIN": "http://localhost:17310", "FOUNDRY_BIND": "127.0.0.1:17310"}

    def prepare(self, **extra):
        return module.prepare(str(self.config), {**self.env, **extra})

    def test_creates_private_capability_and_preserves_it_on_rerun(self):
        path = self.prepare()
        self.assertEqual(path, self.root / "studio-local-setup-token")
        contents = path.read_bytes()
        self.assertGreaterEqual(len(contents.strip()), 32)
        self.assertEqual(path.stat().st_mode & 0o777, 0o600)
        self.assertEqual(self.prepare(), path)
        self.assertEqual(path.read_bytes(), contents)

    def test_studio_names_take_precedence_over_legacy_names(self):
        self.assertIsNone(self.prepare(STUDIO_LOCAL_AUTH="false", FOUNDRY_LOCAL_AUTH="true"))
        self.assertIsNone(self.prepare(STUDIO_PUBLIC_ORIGIN="https://studio.example"))
        self.assertEqual(list(self.root.iterdir()), [self.config])

    def test_explicit_disabled_setting_creates_nothing(self):
        self.assertIsNone(self.prepare(FOUNDRY_LOCAL_AUTH="false"))
        self.assertEqual(list(self.root.iterdir()), [self.config])

    def test_nonlocal_and_federated_modes_are_not_enabled_implicitly(self):
        for extra in [
            {"FOUNDRY_PUBLIC_ORIGIN": "https://studio.example"},
            {"FOUNDRY_BIND": "0.0.0.0:17310"},
            {"FOUNDRY_FEDERATION_MODE": "tenant"},
            {"FOUNDRY_FEDERATION_MODE": "dashboard"},
        ]:
            self.assertIsNone(self.prepare(**extra))
        self.assertEqual(list(self.root.iterdir()), [self.config])

    def test_explicit_enablement_rejects_nonlocal_origin_or_bind(self):
        for extra in [
            {"FOUNDRY_PUBLIC_ORIGIN": "https://studio.example"},
            {"FOUNDRY_PUBLIC_ORIGIN": "http://localhost.example:17310"},
            {"FOUNDRY_PUBLIC_ORIGIN": "http://localhost:17310/"},
            {"FOUNDRY_BIND": "0.0.0.0:17310"},
            {"FOUNDRY_FEDERATION_MODE": "tenant"},
        ]:
            with self.assertRaises(ValueError):
                self.prepare(FOUNDRY_LOCAL_AUTH="true", **extra)

    def test_rejects_symlink_and_weak_permissions_without_replacing_capability(self):
        path = self.root / "studio-local-setup-token"
        target = self.root / "existing"
        target.write_text("a" * 64)
        target.chmod(0o600)
        path.symlink_to(target)
        with self.assertRaises(ValueError):
            self.prepare()
        self.assertEqual(target.read_text(), "a" * 64)
        path.unlink()
        path.write_text("b" * 64)
        path.chmod(0o644)
        with self.assertRaises(ValueError):
            self.prepare()
        self.assertEqual(path.read_text(), "b" * 64)

    def test_rejects_hardlinked_capability(self):
        path = self.prepare()
        os.link(path, self.root / "second-link")
        with self.assertRaises(ValueError):
            self.prepare()

    def test_accepts_a_canonical_ipv6_loopback(self):
        self.assertIsNotNone(self.prepare(FOUNDRY_PUBLIC_ORIGIN="http://[::1]:17310", FOUNDRY_BIND="[::1]:17310"))

    def test_accepts_default_port_but_not_noncanonical_origin(self):
        self.assertIsNotNone(self.prepare(FOUNDRY_PUBLIC_ORIGIN="https://localhost"))
        with self.assertRaises(ValueError):
            self.prepare(FOUNDRY_LOCAL_AUTH="true", FOUNDRY_PUBLIC_ORIGIN="http://localhost:80")

    def test_launcher_exports_only_the_file_path_and_never_its_contents(self):
        binary = self.root / "target/debug/studio"
        binary.parent.mkdir(parents=True)
        binary.write_text("#!/bin/sh\nprintf '%s\\n' \"$STUDIO_LOCAL_AUTH\" \"$STUDIO_LOCAL_SETUP_TOKEN_FILE\"\n")
        binary.chmod(0o700)
        self.config.write_text(
            f"STUDIO_PUBLIC_ORIGIN=http://localhost:17310\nSTUDIO_BIND=127.0.0.1:17310\nCARGO_TARGET_DIR={self.root}/target\n"
        )
        command = ["bash", str(Path(__file__).with_name("run-local.sh")), str(self.config)]
        env = {key: value for key, value in os.environ.items() if not key.startswith(("FOUNDRY_", "STUDIO_"))}
        completed = subprocess.run(command, env=env, text=True, capture_output=True, check=True)
        self.assertEqual(completed.stdout.splitlines(), ["true", str(self.root / "studio-local-setup-token")])
        token = (self.root / "studio-local-setup-token").read_text().strip()
        self.assertNotIn(token, completed.stdout + completed.stderr)

    def test_rejects_tokens_outside_the_backend_contract(self):
        path = self.root / "studio-local-setup-token"
        for value in ["a" * 129, "a" * 32 + ":", "a" * 32 + " " + "b", "a" * 257]:
            path.write_text(value)
            path.chmod(0o600)
            with self.subTest(value=value), self.assertRaises(ValueError):
                self.prepare()
            self.assertEqual(path.read_text(), value)

    def test_rejects_short_existing_capability(self):
        path = self.root / "studio-local-setup-token"
        path.write_text("short")
        path.chmod(0o600)
        with self.assertRaises(ValueError):
            self.prepare()
        self.assertEqual(path.read_text(), "short")


if __name__ == "__main__":
    unittest.main()
