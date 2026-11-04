#!/usr/bin/env python3
"""Integrity fixtures for the legacy helper-only reader migration."""
import base64
import copy
import hashlib
import importlib.util
import json
from pathlib import Path
import subprocess
import tempfile
import unittest


def module(name, filename):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(filename))
    value = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(value)
    return value


bridge = module("reader_bridge", "native-reader-bridge.py")
mac = module("mac_recipe", "native-local-darwin.py")
fixtures = module("portable_fixture", "portable-native-release-test.py")


class BridgeTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.root = Path(self.temporary.name)
        self.private_key, self.public_key = self.root / "test.key", self.root / "test.pub"
        subprocess.run(["openssl", "genpkey", "-algorithm", "EC", "-pkeyopt", "ec_paramgen_curve:P-256",
                        "-out", str(self.private_key)], check=True, capture_output=True)
        subprocess.run(["openssl", "pkey", "-in", str(self.private_key), "-pubout", "-out", str(self.public_key)],
                       check=True, capture_output=True)
        self.repository = self.root / "source"
        self.repository.mkdir()
        for command in (["init", "-q"], ["config", "user.name", "Fixture"],
                        ["config", "user.email", "fixture@example.invalid"]):
            subprocess.run(["git", *command], cwd=self.repository, check=True)
        (self.repository / "source.txt").write_text("new reader source")
        (self.repository / "packages/system").mkdir(parents=True)
        (self.repository / "packages/system/Cargo.toml").write_text('[package]\nname = "system-setup"\nversion = "0.1.4"\n')
        subprocess.run(["git", "add", "."], cwd=self.repository, check=True)
        subprocess.run(["git", "commit", "-qm", "fixture"], cwd=self.repository, check=True)
        self.commit = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=self.repository, text=True).strip()
        self.tree = subprocess.check_output(["git", "rev-parse", "HEAD^{tree}"], cwd=self.repository, text=True).strip()
        self.payload = self.root / "helper"
        (self.payload / "bin").mkdir(parents=True)
        for name in ("system",):
            path = self.payload / "bin" / name
            path.write_bytes(b"\xcf\xfa\xed\xfe\x0c\x00\x00\x01" + b"\0" * 24 + name.encode())
            path.chmod(0o755)
        self.receipt = self.root / "helper-receipt.json"
        self.receipt.write_text(json.dumps({"schemaVersion": 1, "artifact": "system-helper", "version": "0.1.4",
            "sourceCommit": self.commit, "platform": mac.PLATFORM,
            "inputs": [{"sourceCommit": self.commit, "sourceTree": self.tree}], "files": mac.files(self.payload)}))
        self.archive = self.root / "helper-new.tar.gz"
        self.helper = self.root / "helper.json"
        self.save_helper()
        self.catalog = fixtures.catalog()
        del self.catalog["profile"]["services"]["identity"]
        del self.catalog["profile"]["artifacts"]["zitadel"]
        self.catalog["order"].remove("identity")
        del self.catalog["readiness"]["identity"]
        self.catalog["profile"]["artifacts"]["system-helper"] = self.catalog["profile"]["artifacts"].pop("admission")
        self.catalog["profile"]["services"]["admission"]["artifact"] = "system-helper"
        self.catalog["files"] = [{"path": "private-config", "content": "{secret:retained}"}]
        self.catalog["initialise"] = [{"artifact": "postgresql", "arguments": ["data/postgresql"]}]
        self.catalog["applications"]["manifest"]["assets"] = {
            a["archive"]: {"sha256": a["sha256"], "bytes": a["bytes"]}
            for a in self.catalog["profile"]["artifacts"].values()}
        self.catalog_path = self.root / "baseline-catalog.json"
        self.catalog_path.write_bytes(mac.encoded(self.catalog))
        self.release = {"schema_version": 1, "generation": 3, "release_id": "old-release", "system_version": "0.1.13-macos.2",
            "platform": "darwin-arm64", "catalog": {"uri": bridge.PREFIX + "old-release/system-native-local-darwin-arm64.json",
            "sha256": mac.sha(self.catalog_path), "bytes": self.catalog_path.stat().st_size},
            "compatibility": {"host_protocol_min": 1, "host_protocol_max": 1, "backward_compatible": True,
                "store_schema_ranges": {}, "authored_owner_revision": "source:original-owner"},
            "artifacts": {name: {"kind": "application", "version": "0.1.3", "uri": bridge.PREFIX + "old-release/" + a["archive"],
                "sha256": a["sha256"], "bytes": a["bytes"], "source_commit": a["sourceCommit"]}
                for name, a in self.catalog["profile"]["artifacts"].items()}}
        self.sign_baseline()

    def sign_baseline(self):
        raw = mac.encoded(self.release)
        raw_path, signature = self.root / "payload.json", self.root / "signature"
        raw_path.write_bytes(raw)
        subprocess.run(["openssl", "dgst", "-sha256", "-sign", str(self.private_key), "-out", str(signature), str(raw_path)],
                       check=True, capture_output=True)
        self.envelope = self.root / "baseline-envelope.json"
        self.envelope.write_text(json.dumps({"schema_version": 1, "key_id": "test-key",
            "payload": base64.b64encode(raw).decode(), "signature": base64.b64encode(signature.read_bytes()).decode()}))

    def tearDown(self):
        self.temporary.cleanup()

    def save_helper(self):
        self.archive.unlink(missing_ok=True)
        mac.archive(self.payload, mac.files(self.payload), self.archive)
        self.helper.write_text(json.dumps({"component": "system-helper", "sourceCommit": self.commit,
            "payload": str(self.payload), "receipt": str(self.receipt), "repository": str(self.repository),
            "archive": str(self.archive), "sha256": mac.sha(self.archive), "bytes": self.archive.stat().st_size}))

    def generate(self, **options):
        args = dict(envelope=self.envelope, catalog_path=self.catalog_path, helper_path=self.helper,
                    release_id="reader-bridge", generation=4, system_version="0.1.14-reader.1",
                    output=self.root / "output", public_key=self.public_key)
        args.update(options)
        return bridge.generate(**args)

    def test_only_helper_binding_and_explicit_release_identity_change(self):
        result = self.generate()
        next_catalog = mac.load(self.root / "output/system-native-local-darwin-arm64.json")
        next_release = mac.load(self.root / "output/system-update-local-darwin-arm64.payload.json")
        restored_catalog = copy.deepcopy(next_catalog)
        restored_catalog["profile"]["artifacts"]["system-helper"] = self.catalog["profile"]["artifacts"]["system-helper"]
        restored_catalog["applications"]["manifest"]["assets"] = self.catalog["applications"]["manifest"]["assets"]
        self.assertEqual(restored_catalog, bridge.retire_publishers(self.catalog, drop_composition=False))
        self.assertNotIn("identity", next_catalog["profile"]["services"])
        self.assertIn("postgresql", next_catalog["profile"]["artifacts"])
        for name, pin in self.release["artifacts"].items():
            if name != "system-helper":
                self.assertEqual(next_release["artifacts"][name], pin)
        self.assertEqual(next_release["compatibility"], self.release["compatibility"])
        self.assertEqual(next_release["artifacts"]["system-helper"]["version"], "0.1.4")
        self.assertTrue(next_release["catalog"]["uri"].startswith(bridge.PREFIX))
        self.assertFalse(result["signed"])
        self.assertFalse(result["runtime_qualified"])
        self.assertFalse((self.root / "output/system-update-local-darwin-arm64.json").exists())
        self.assertEqual((self.root / "output/helper-new.tar.gz").read_bytes(), self.archive.read_bytes())

    def test_helper_bridge_preserves_false_application_compatibility(self):
        self.release["compatibility"]["backward_compatible"] = False
        self.sign_baseline()
        self.generate()
        result = mac.load(self.root / "output/system-update-local-darwin-arm64.payload.json")
        self.assertEqual(result["compatibility"], self.release["compatibility"])
        self.assertIs(result["compatibility"]["backward_compatible"], False)
        for name, pin in self.release["artifacts"].items():
            if name != "system-helper":
                self.assertEqual(result["artifacts"][name], pin)

    def test_helper_update_retires_the_old_publication_service(self):
        self.catalog["profile"]["services"]["admission"]["executable"] = "bin/system-admission"
        self.catalog["readiness"]["admission"] = {"http": "http://127.0.0.1:8092/healthz"}
        self.catalog["initialise"].append({"service": "admission", "arguments": [],
                                           "unlessExists": "obsolete-ledger"})
        self.catalog["files"].append({"path": "config/registry-admission.json", "content": "{}"})
        self.catalog["previewPipeline"] = {"projects": [{"publisher": "bin/system-worker"}]}
        self.catalog_path.write_bytes(mac.encoded(self.catalog))
        self.release["catalog"].update(sha256=mac.sha(self.catalog_path),
                                       bytes=self.catalog_path.stat().st_size)
        self.sign_baseline()
        before = copy.deepcopy(self.catalog)
        self.generate()
        actual = mac.load(self.root / "output/system-native-local-darwin-arm64.json")
        self.assertEqual(self.catalog, before)
        self.assertNotIn("admission", actual["profile"]["services"])
        self.assertNotIn("admission", actual["order"])
        self.assertNotIn("admission", actual["readiness"])
        self.assertFalse(any(item.get("service") == "admission" for item in actual["initialise"]))
        self.assertFalse(any(item.get("path") == "config/registry-admission.json" for item in actual["files"]))
        self.assertNotIn("previewPipeline", actual)
        self.assertEqual(actual["profile"]["services"]["studio"], before["profile"]["services"]["studio"])

    def test_tampered_baseline_is_rejected_before_output(self):
        value = mac.load(self.envelope)
        value["payload"] = base64.b64encode(b"{}").decode()
        self.envelope.write_text(json.dumps(value))
        with self.assertRaisesRegex(ValueError, "signature"):
            self.generate()
        self.assertFalse((self.root / "output").exists())

    def test_catalog_and_helper_checksums_are_bound_to_recorded_bytes(self):
        self.catalog_path.write_bytes(self.catalog_path.read_bytes() + b" ")
        with self.assertRaisesRegex(ValueError, "checksum or size"):
            self.generate()
        self.catalog_path.write_bytes(mac.encoded(self.catalog))
        self.archive.write_bytes(b"unrecorded")
        with self.assertRaisesRegex(ValueError, "checksum or size"):
            self.generate()
        self.assertFalse((self.root / "output").exists())

    def test_owned_system_executable_is_required(self):
        (self.payload / "bin/system").rename(self.payload / "bin/unrelated")
        value = mac.load(self.receipt)
        value["files"] = mac.files(self.payload)
        self.receipt.write_text(json.dumps(value))
        self.save_helper()
        with self.assertRaisesRegex(ValueError, "System CLI executable"):
            self.generate()

    def test_source_tree_cannot_be_relabelled(self):
        value = mac.load(self.receipt)
        value["inputs"][0]["sourceTree"] = "0" * 40
        self.receipt.write_text(json.dumps(value))
        with self.assertRaisesRegex(ValueError, "source tree differs"):
            self.generate()

    def test_component_builder_report_accepts_an_explicit_source_checkout(self):
        report = mac.load(self.helper)
        del report["repository"]
        self.helper.write_text(json.dumps(report))
        with self.assertRaisesRegex(ValueError, "source checkout is required"):
            self.generate()
        result = self.generate(helper_source=self.repository)
        self.assertEqual(result["helper_source_commit"], self.commit)

    def test_helper_executables_cannot_be_replaced_with_scripts(self):
        (self.payload / "bin/system").write_text("#!/bin/sh\nexit 0\n")
        value = mac.load(self.receipt)
        value["files"] = mac.files(self.payload)
        self.receipt.write_text(json.dumps(value))
        self.save_helper()
        with self.assertRaisesRegex(ValueError, "native Mac binary"):
            self.generate()

    def test_invalid_or_stale_release_identity_and_existing_output_are_rejected(self):
        for options in ({"generation": 3}, {"generation": True}, {"generation": 2**64}, {"release_id": "../outside"},
                        {"release_id": "old-release"}, {"system_version": "bad/version"}):
            with self.subTest(options=options), self.assertRaises(ValueError):
                self.generate(**options)
        self.generate()
        with self.assertRaisesRegex(ValueError, "new absolute directory"):
            self.generate()


class LinuxBridgeTests(unittest.TestCase):
    def setUp(self):
        self.fixture = BridgeTests()
        self.fixture.setUp()
        self.addCleanup(self.fixture.tearDown)
        f = self.fixture
        self.platform = {"os":"linux", "architecture":"x86_64"}
        for path in (f.payload / "bin").iterdir():
            header = bytearray(64)
            header[:6] = b"\x7fELF\x02\x01"
            header[18:20] = (62).to_bytes(2,"little")
            path.write_bytes(bytes(header) + path.name.encode())
        receipt = mac.load(f.receipt)
        receipt.update(platform=self.platform, files=mac.files(f.payload))
        f.receipt.write_text(json.dumps(receipt))
        f.save_helper()
        artifacts = f.catalog["profile"]["artifacts"]
        for name in ("native-tools","node","go","minio-client"):
            artifacts[name] = {**copy.deepcopy(artifacts["system-helper"]), "archive":name+".tar.gz",
                               "sha256":hashlib.sha256(name.encode()).hexdigest()}
        for artifact in artifacts.values():
            artifact["platform"] = self.platform
        f.catalog["applications"]["manifest"]["assets"] = {a["archive"]:{"sha256":a["sha256"],"bytes":a["bytes"]}
                                                           for a in artifacts.values()}
        f.catalog_path.write_bytes(mac.encoded(f.catalog))
        f.release.update(platform="linux-x86_64", image={"self_link":"https://www.googleapis.com/compute/v1/projects/system-test/global/images/existing-image",
                         "minimum_machine_type":"e2-small","boot_disk_gib":20,"data_disk_gib":10})
        prefix = "gs://system-test-system-artifacts/releases/old-release/"
        f.release["catalog"] = {"uri":prefix+"system-native-local-linux-x86_64.json",
                                "sha256":mac.sha(f.catalog_path),"bytes":f.catalog_path.stat().st_size}
        f.release["artifacts"] = {name:{"kind":"application","version":"0.1.2","uri":prefix+a["archive"],
                                       "sha256":a["sha256"],"bytes":a["bytes"],"source_commit":a["sourceCommit"]}
                                    for name,a in artifacts.items()}
        f.sign_baseline()

    def test_linux_bridge_preserves_fifteen_other_pins_image_and_catalog(self):
        f = self.fixture
        proof = f.generate()
        result = mac.load(f.root / "output/manifest.payload.json")
        catalog = mac.load(f.root / "output/system-native-local-linux-x86_64.json")
        self.assertEqual(len(result["artifacts"]),16)
        self.assertEqual(result["image"],f.release["image"])
        self.assertEqual(result["compatibility"],f.release["compatibility"])
        for name,pin in f.release["artifacts"].items():
            if name != "system-helper":self.assertEqual(result["artifacts"][name],pin)
        self.assertEqual(catalog["profile"]["services"],bridge.retire_publishers(f.catalog, drop_composition=False)["profile"]["services"])
        restored = copy.deepcopy(catalog)
        restored["profile"]["artifacts"]["system-helper"] = f.catalog["profile"]["artifacts"]["system-helper"]
        restored["applications"]["manifest"]["assets"] = f.catalog["applications"]["manifest"]["assets"]
        self.assertEqual(restored, bridge.retire_publishers(f.catalog, drop_composition=False))
        self.assertTrue(result["catalog"]["uri"].startswith("gs://system-test-system-artifacts/releases/reader-bridge/"))
        self.assertTrue(result["artifacts"]["system-helper"]["uri"].startswith("gs://"))
        self.assertTrue(proof["migration_only"])
        self.assertFalse((f.root / "output/manifest.json").exists())

    def test_linux_bridge_rejects_a_mac_helper(self):
        f = self.fixture
        (f.payload / "bin/system").write_bytes(b"\xcf\xfa\xed\xfe\x0c\x00\x00\x01" + b"\0"*24)
        receipt=mac.load(f.receipt);receipt["files"]=mac.files(f.payload)
        f.receipt.write_text(json.dumps(receipt));f.save_helper()
        with self.assertRaisesRegex(ValueError,"Linux|platform|schema-1 Mac"):
            f.generate()

    def test_linux_owning_receipt_binds_report_version_to_exact_source(self):
        f = self.fixture
        receipt = mac.load(f.receipt)
        del receipt["version"]
        f.receipt.write_text(json.dumps(receipt))
        report = mac.load(f.helper)
        report["version"] = "0.1.5"
        f.helper.write_text(json.dumps(report))
        with self.assertRaisesRegex(ValueError, "version differs from its owning source"):
            f.generate()
        report["version"] = "0.1.4"
        f.helper.write_text(json.dumps(report))
        result = f.generate()
        self.assertEqual(result["helper_version"], "0.1.4")


if __name__ == "__main__":
    unittest.main()
