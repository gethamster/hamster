#!/usr/bin/env python3
"""The local launcher validates dedicated identity without creating credentials."""
import importlib.util
import os
from pathlib import Path
import tempfile
import unittest

spec = importlib.util.spec_from_file_location("prepare_identity", Path(__file__).with_name("prepare-local-auth.py"))
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)


class IdentityPreparation(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name).resolve()
        self.config = self.root / "backend.env"
        self.config.write_text("# synthetic operator configuration\n")
        self.config.chmod(0o600)
        self.key = self.root / "service-key.json"
        self.key.write_text('{"fixture":true}')
        self.key.chmod(0o600)
        self.env = {"STUDIO_ZITADEL_API_URL": "http://127.0.0.1:17881", "STUDIO_OIDC_ISSUER": "http://localhost:17881", "STUDIO_OIDC_CLIENT_ID": "fixture-client", "STUDIO_ZITADEL_ORG_ID": "fixture-org", "STUDIO_IDENTITY_MODE": "local", "STUDIO_ZITADEL_SERVICE_KEY_FILE": str(self.key)}

    def test_validates_and_retains_existing_state_in_all_modes(self):
        before = {p.name:p.read_bytes() for p in self.root.iterdir()}
        for mode in ("local", "hosted"):
            for federation in ("off", "dashboard", "tenant"):
                self.assertIsNone(module.prepare(str(self.config), self.env | {"STUDIO_IDENTITY_MODE": mode, "STUDIO_FEDERATION_MODE": federation}))
        self.assertEqual({p.name:p.read_bytes() for p in self.root.iterdir()}, before)

    def test_missing_identity_fails_even_if_legacy_local_auth_disabled(self):
        for key in self.env:
            env = self.env | {"FOUNDRY_LOCAL_AUTH":"false"}
            del env[key]
            with self.assertRaises(ValueError):
                module.prepare(str(self.config), env)

    def test_public_http_and_noncanonical_origins_fail(self):
        for origin in ("http://identity.example", "https://identity.example/", "https://user:pass@identity.example", "https://identity.example?x=1"):
            with self.assertRaises(ValueError):
                module.prepare(str(self.config), self.env | {"STUDIO_OIDC_ISSUER":origin})

    def test_private_symlink_and_hardlink_credentials_fail_unchanged(self):
        contents=self.key.read_bytes()
        self.key.chmod(0o644)
        with self.assertRaises(ValueError): module.prepare(str(self.config),self.env)
        self.key.chmod(0o600)
        other=self.root / "other"
        os.link(self.key,other)
        with self.assertRaises(ValueError): module.prepare(str(self.config),self.env)
        other.unlink()
        other.symlink_to(self.key)
        with self.assertRaises(ValueError): module.prepare(str(self.config),self.env | {"STUDIO_ZITADEL_SERVICE_KEY_FILE":str(other)})
        self.assertEqual(self.key.read_bytes(),contents)


if __name__ == "__main__": unittest.main()
