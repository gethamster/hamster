"""Native-profile contracts use actual archives/processes without a Docker daemon."""
import hashlib
import importlib.util
import io
import json
import os
import pathlib
import subprocess
import sys
import tarfile
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts/native-profile.py"


class NativeProfileTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.root = pathlib.Path(self.temporary.name).resolve()
        self.state = self.root / "private"
        import platform
        self.platform = {"os": platform.system().lower(), "architecture": platform.machine()}

    def tearDown(self):
        self.temporary.cleanup()

    def fixture(self, extra=None, program=None):
        archive = self.root / "component.tar.gz"
        program = program or b'import json,os; print(json.dumps({"sandbox":os.environ.get("ADAM_SANDBOX"),"docker":os.environ.get("DOCKER_HOST"),"secret":os.environ.get("OWNER_INPUT"),"cwd":os.getcwd(),"args":__import__("sys").argv[1:]}))'
        with tarfile.open(archive, "w:gz") as tar:
            entry = tarfile.TarInfo("package/bin/server.py")
            entry.size = len(program)
            entry.mode = 0o755
            tar.addfile(entry, io.BytesIO(program))
            if extra:
                tar.addfile(extra)
        profile = {"schemaVersion": 1, "name": "native-test", "artifacts": {"agent": {
            "archive": archive.name, "sha256": hashlib.sha256(archive.read_bytes()).hexdigest(),
            "bytes": archive.stat().st_size, "platform": self.platform, "sourceCommit": "a" * 40}},
            "services": {"agent": {"artifact": "agent", "role": "agent", "executable": "package/bin/server.py",
                "interpreter": "python3", "arguments": ["--port", "{port:http}"],
                "ports": {"http": 18001}, "stateDirectories": ["agent"], "environment": {"APP_STATE": "{state}/agent"},
                "inheritEnvironment": ["OWNER_INPUT"]}}}
        path = self.root / "profile.json"
        path.write_text(json.dumps(profile))
        return path, profile

    def call(self, *arguments, env=None):
        return subprocess.run([sys.executable, str(SCRIPT), *map(str, arguments)],
                              cwd="/tmp", env=env, text=True, capture_output=True)

    def test_prepare_and_foreground_exec_without_ambient_docker_or_secrets(self):
        path, _ = self.fixture()
        prepared = self.call("prepare", path, "--state-dir", self.state)
        self.assertEqual(prepared.returncode, 0, prepared.stderr)
        second = self.call("prepare", path, "--state-dir", self.state)
        self.assertEqual(second.returncode, 0, second.stderr)
        env = dict(os.environ, OWNER_INPUT="explicit-input", DOCKER_HOST="tcp://forbidden:2375", ADAM_SANDBOX="docker")
        result = self.call("run", path, "agent", "--state-dir", self.state, env=env)
        self.assertEqual(result.returncode, 0, result.stderr)
        value = json.loads(result.stdout)
        self.assertEqual(value["sandbox"], "process")
        self.assertIsNone(value["docker"])
        self.assertEqual(value["secret"], "explicit-input")
        self.assertEqual(value["args"], ["--port", "18001"])
        self.assertEqual(value["cwd"], str(self.state))
        self.assertEqual(self.state.stat().st_mode & 0o777, 0o700)
        receipts = list((self.state / "artifacts").glob("*/receipt.json"))
        self.assertNotIn("explicit-input", receipts[0].read_text())

    def test_corruption_platform_and_archive_escape_fail_before_launch(self):
        for case in ["digest", "platform", "link", "escape"]:
            with self.subTest(case=case):
                entry = None
                if case == "link":
                    entry = tarfile.TarInfo("package/link")
                    entry.type = tarfile.SYMTYPE
                    entry.linkname = "/tmp/escape"
                if case == "escape":
                    entry = tarfile.TarInfo("../escaped")
                path, profile = self.fixture(entry)
                if case == "digest":
                    profile["artifacts"]["agent"]["sha256"] = "b" * 64
                if case == "platform":
                    profile["artifacts"]["agent"]["platform"]["os"] = "wrong-os"
                path.write_text(json.dumps(profile))
                result = self.call("prepare", path, "--state-dir", self.state / case)
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse((self.root / "escaped").exists())
                self.assertFalse((self.state / case / "artifacts").exists())

    def test_ambient_home_credentials_are_not_selected(self):
        program = b'import json,os; print(json.dumps({"home":os.environ["HOME"],"ambient":os.path.exists(os.path.join(os.environ["HOME"],"ambient.private"))}))'
        path, _ = self.fixture(program=program)
        ambient = self.root / "owner-home"
        ambient.mkdir()
        (ambient / "ambient.private").write_text("not-an-owner-input")
        self.assertEqual(self.call("prepare", path, "--state-dir", self.state).returncode, 0)
        result = self.call("run", path, "agent", "--state-dir", self.state, env=dict(os.environ, HOME=str(ambient)))
        self.assertEqual(result.returncode, 0, result.stderr)
        value = json.loads(result.stdout)
        self.assertFalse(value["ambient"])
        self.assertEqual(value["home"], str(self.state / "home/agent"))

    def test_archive_binary_header_must_match_declared_host(self):
        import struct
        # An archive label cannot authorize a binary for another architecture.
        other = 62 if self.platform["architecture"] in ["arm64", "aarch64"] else 183
        header = b"\x7fELF\x02\x01" + b"\0" * 12 + struct.pack("<H", other) + b"\0" * 44
        path, _ = self.fixture(program=header)
        result = self.call("prepare", path, "--state-dir", self.state)
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse((self.state / "artifacts").exists())

    def test_modified_extracted_program_is_rejected(self):
        path, _ = self.fixture()
        self.assertEqual(self.call("prepare", path, "--state-dir", self.state).returncode, 0)
        program = next((self.state / "artifacts").glob("*/package/bin/server.py"))
        program.write_text('print("should-not-run")')
        result = self.call("run", path, "agent", "--state-dir", self.state)
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn("should-not-run", result.stdout)

    def test_receipt_cannot_authorize_modified_executable(self):
        path, _ = self.fixture()
        self.assertEqual(self.call("prepare", path, "--state-dir", self.state).returncode, 0)
        receipt_path = next((self.state / "artifacts").glob("*/receipt.json"))
        program = receipt_path.parent / "package/bin/server.py"
        program.write_text('print("should-not-run")')
        receipt = json.loads(receipt_path.read_text())
        receipt["files"]["package/bin/server.py"] = hashlib.sha256(program.read_bytes()).hexdigest()
        receipt_path.write_text(json.dumps(receipt))
        self.assertNotEqual(self.call("run", path, "agent", "--state-dir", self.state).returncode, 0)

    def test_checkout_and_symlink_state_are_rejected(self):
        path, _ = self.fixture()
        for state in [ROOT / "apps/agent/native-test-state", self.root / "linked"]:
            if state.name == "linked":
                state.symlink_to(self.root, target_is_directory=True)
            result = self.call("prepare", path, "--state-dir", state)
            self.assertNotEqual(result.returncode, 0)
        self.assertFalse((ROOT / "apps/agent/native-test-state").exists())

    def test_manifest_rejects_docker_environment_and_duplicate_ports(self):
        path, profile = self.fixture()
        profile["services"]["agent"]["inheritEnvironment"].append("DOCKER_HOST")
        path.write_text(json.dumps(profile))
        self.assertNotEqual(self.call("prepare", path, "--state-dir", self.state).returncode, 0)
        profile["services"]["agent"]["inheritEnvironment"].remove("DOCKER_HOST")
        profile["services"]["other"] = dict(profile["services"]["agent"])
        path.write_text(json.dumps(profile))
        self.assertNotEqual(self.call("prepare", path, "--state-dir", self.state).returncode, 0)


if __name__ == "__main__":
    unittest.main()
