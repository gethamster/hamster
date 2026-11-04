#!/usr/bin/env python3
"""Focused contracts for public release mirroring and the POSIX installer."""
import base64
import hashlib
import importlib.util
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
from unittest import mock


ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("public_mirror", ROOT / "scripts/mirror-public-releases.py")
mirror = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mirror)


def artifact(uri, value):
    return {"uri": uri, "sha256": hashlib.sha256(value).hexdigest(), "bytes": len(value)}


class MirrorPlanTests(unittest.TestCase):
    def test_writer_secret_is_bound_to_the_public_bucket(self):
        valid = {
            "account_id": mirror.R2_ACCOUNT_ID,
            "access_key_id": "access",
            "secret_access_key": "secret",
            "bucket": mirror.R2_BUCKET,
            "endpoint": mirror.R2_ENDPOINT,
        }
        with mock.patch.object(mirror.subprocess, "check_output", return_value=json.dumps(valid)):
            self.assertEqual(mirror.credentials(), valid)
        for name, value in (("bucket", "another-bucket"), ("endpoint", "https://other.example")):
            with self.subTest(name=name), mock.patch.object(
                    mirror.subprocess, "check_output", return_value=json.dumps({**valid, name: value})):
                with self.assertRaisesRegex(ValueError, "unexpected account or bucket"):
                    mirror.credentials()

    def test_plan_preserves_names_and_keeps_release_objects_immutable(self):
        catalog = {"tracks": {
            "general-release": {
                "release_id": "v1.2.3",
                "targets": {"local-linux-x86_64": {"manifest": artifact("gs://private/release.json", b"manifest")}},
                "components": {"system-helper": {"artifacts": {
                    "local-linux-x86_64": artifact("gs://private/system-v1.tar.gz", b"binary")}}},
            },
            "early-release": {
                "release_id": "v1.2.4",
                "targets": {},
                "components": {"system-helper": {"artifacts": {
                    "local-linux-x86_64": artifact("https://github.com/acme/repo/releases/download/v1/system-v2.tar.gz", b"next")}}},
            },
        }}
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            key, install = root / "key.pem", root / "install.sh"
            key.write_text("public key")
            install.write_text("#!/bin/sh\n")
            plan = mirror.release_plan(catalog, b"catalog", b"signature", key, install)
        self.assertEqual(plan["channels/tracks.json"]["cache_control"], mirror.SHORT_CACHE)
        self.assertEqual(plan["install.sh"]["cache_control"], mirror.INSTALL_CACHE)
        self.assertEqual(plan["releases/v1.2.3/system-v1.tar.gz"]["source_uri"], "gs://private/system-v1.tar.gz")
        self.assertEqual(plan["releases/v1.2.4/system-v2.tar.gz"]["source_uri"],
                         "https://github.com/acme/repo/releases/download/v1/system-v2.tar.gz")
        self.assertNotIn("body", plan["releases/v1.2.3/system-v1.tar.gz"])

    def test_plan_rejects_conflicting_original_names_in_one_release(self):
        first, second = artifact("gs://private/a/shared.tar.gz", b"one"), artifact("gs://private/b/shared.tar.gz", b"two")
        catalog = {"tracks": {"general-release": {
            "release_id": "v1",
            "targets": {},
            "components": {"one": {"artifacts": {"local-linux-x86_64": first}},
                           "two": {"artifacts": {"local-linux-x86_64": second}}},
        }}}
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            key, install = root / "key.pem", root / "install.sh"
            key.write_text("key")
            install.write_text("script")
            with self.assertRaisesRegex(ValueError, "share a public release path"):
                mirror.release_plan(catalog, b"catalog", b"signature", key, install)


class InstallScriptTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.bin = self.root / "bin"
        self.bin.mkdir()
        self.log = self.root / "urls"
        self.catalog = self.root / "catalog.json"
        self.archive = self.root / "system.tar.gz"
        payload = b"system binary"
        archive_root = self.root / "archive"
        (archive_root / "bin").mkdir(parents=True)
        (archive_root / "bin/system").write_bytes(payload)
        subprocess.run(["tar", "-czf", str(self.archive), "-C", str(archive_root), "bin"], check=True)
        archive = artifact("gs://private/system.tar.gz", self.archive.read_bytes())
        self.catalog.write_text(json.dumps({"tracks": {
            "general-release": {"release_id": "general-v1", "components": {"system-helper": {"artifacts": {
                "local-linux-x86_64": archive}}}},
            "early-release": {"release_id": "early-v2", "components": {"system-helper": {"artifacts": {
                "local-linux-x86_64": archive}}}},
        }}))
        self.command("uname", """#!/bin/sh
if [ "$1" = -s ]; then echo "$SUPABUILD_TEST_UNAME_S"; else echo "$SUPABUILD_TEST_UNAME_M"; fi
""")
        self.command("openssl", "#!/bin/sh\nexit 0\n")
        self.command("curl", """#!/bin/sh
url=$5
out=$7
printf '%s\\n' "$url" >> "$SUPABUILD_TEST_URLS"
case "$url" in
  */channels/tracks.json) cp "$SUPABUILD_TEST_CATALOG" "$out" ;;
  */channels/tracks.json.sig) : >"$out" ;;
  */releases/*) cp "$SUPABUILD_TEST_ARCHIVE" "$out" ;;
  *) exit 1 ;;
esac
""")

    def command(self, name, body):
        path = self.bin / name
        path.write_text(body)
        path.chmod(0o755)

    def run_install(self, *args, system="Linux", machine="x86_64"):
        environment = {
            "PATH": str(self.bin) + ":" + str(Path("/usr/bin")),
            "SUPABUILD_TEST_UNAME_S": system,
            "SUPABUILD_TEST_UNAME_M": machine,
            "SUPABUILD_TEST_URLS": str(self.log),
            "SUPABUILD_TEST_CATALOG": str(self.catalog),
            "SUPABUILD_TEST_ARCHIVE": str(self.archive),
            "HOME": str(self.root / "home"),
            "TMPDIR": str(self.root),
        }
        return subprocess.run(["sh", str(ROOT / "distribution/install.sh"), *args], text=True,
                              capture_output=True, env=environment)

    def test_track_selects_its_exact_release(self):
        result = self.run_install("--track", "early-release")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("/releases/early-v2/system.tar.gz", self.log.read_text())
        self.assertTrue((self.root / "home/.local/bin/system").is_file())

    def test_linux_arm64_never_substitutes_the_amd64_artifact(self):
        result = self.run_install(system="Linux", machine="aarch64")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("has no build for linux-arm64", result.stderr)
        self.assertNotIn("/releases/", self.log.read_text())


if __name__ == "__main__":
    unittest.main()
