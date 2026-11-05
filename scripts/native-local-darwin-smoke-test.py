#!/usr/bin/env python3
"""Focused safety and frozen-input checks for the real Mac smoke driver."""
import argparse
import base64
import hashlib
import io
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("smoke", Path(__file__).with_name("native-local-darwin-smoke.py"))
smoke = importlib.util.module_from_spec(spec)
spec.loader.exec_module(smoke)


class SmokeTests(unittest.TestCase):
    def test_helper_accepts_packaged_license_and_rejects_unexpected_files(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            for extra in ("LICENSE", "unexpected"):
                archive = root / (extra + ".tar.gz")
                with tarfile.open(archive, "w:gz") as bundle:
                    for name, content in [("bin/system", b"\xcf\xfa\xed\xfe\x0c\x00\x00\x01"), (extra, b"license")]:
                        member = tarfile.TarInfo(name)
                        member.size = len(content)
                        bundle.addfile(member, io.BytesIO(content))
                destination = root / extra
                destination.mkdir()
                if extra == "LICENSE":
                    self.assertEqual(smoke.helper(archive, destination), destination / "bin/system")
                    self.assertEqual((destination / "LICENSE").read_bytes(), b"license")
                else:
                    with self.assertRaisesRegex(ValueError, "invalid helper archive member"):
                        smoke.helper(archive, destination)

    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name).resolve()
        self.key, self.public = self.root / "key", self.root / "public.pem"
        subprocess.run(["openssl", "ecparam", "-name", "prime256v1", "-genkey", "-noout", "-out", self.key], check=True, capture_output=True)
        subprocess.run(["openssl", "pkey", "-in", self.key, "-pubout", "-out", self.public], check=True, capture_output=True)

    def sign(self, value, path):
        data = smoke.encoded(value)
        original, signature = self.root / "payload", self.root / "signature"
        original.write_bytes(data)
        subprocess.run(["openssl", "dgst", "-sha256", "-sign", self.key, "-out", signature, original], check=True, capture_output=True)
        path.write_bytes(smoke.encoded({"schema_version": 1, "key_id": "fixture", "payload": base64.b64encode(data).decode(), "signature": base64.b64encode(signature.read_bytes()).decode()}))

    def fixture(self):
        mirror = self.root / "mirror"
        release = mirror / "r1"
        release.mkdir(parents=True)
        names = ["studio", "agent", "zitadel", "system-helper", "postgres", "clickhouse", "clickstack", "mongodb", "releases", "rustfs", "signals", "walgit"]
        artifacts, components, native_pins = {}, {}, {}
        for name in names:
            asset = release / (name + ".tar.gz")
            asset.write_bytes(("fixture:" + name).encode())
            sha = hashlib.sha256(asset.read_bytes()).hexdigest()
            artifact = {"uri": "https://github.com/gethamster/oss-system/releases/download/r1/" + asset.name, "sha256": sha, "bytes": asset.stat().st_size}
            components[name] = {"version": "0.1.4", "source_commit": "a" * 40, "artifacts": {smoke.TARGET: artifact}}
            native_pins[name] = {**artifact, "kind": "application", "version": "0.1.4", "source_commit": "a" * 40}
            artifacts[name] = {"archive": asset.name, "sha256": sha, "bytes": asset.stat().st_size, "sourceCommit": "a" * 40, "platform": {"os": "darwin", "architecture": "arm64"}}
        services = {name: {"artifact": name, "executable": "bin/app", "arguments": [], "ports": {"http": 17410}} for name in names if name not in {"zitadel", "system-helper"}}
        for service, artifact in [("identity", "zitadel"), ("admission", "system-helper"), ("clickstack-api", "clickstack")]:
            services[service] = {"artifact": artifact, "executable": "bin/app", "arguments": []}
        order = [name for name in services if name not in {"postgres", "identity", "studio"}] + ["postgres", "identity", "studio"]
        catalog = {"schemaVersion": 1, "completeSystem": True, "profile": {"schemaVersion": 1, "artifacts": artifacts, "services": services}, "order": order, "readiness": {"identity": {"http": "http://localhost:1"}}, "applications": {"manifest": {"applications": {"agent": {"local": {"execution": {"profile": "local", "sandboxBackend": "process", "modelProvider": "chatgpt"}}}}}}}
        catalog_path = release / "catalog.json"
        catalog_path.write_bytes(smoke.encoded(catalog))
        native = {"schema_version": 1, "platform": "darwin-arm64", "catalog": {"uri": "https://github.com/gethamster/system/releases/download/r1/catalog.json", "sha256": smoke.digest(catalog_path), "bytes": catalog_path.stat().st_size}, "artifacts": native_pins}
        native_path = release / "native.json"
        self.sign(native, native_path)
        entry = {"generation": 1, "release_id": "r1", "components": components, "feature_flags": {"studio.release-details": True}, "targets": {smoke.TARGET: {"manifest": {"uri": "https://github.com/gethamster/system/releases/download/r1/native.json", "sha256": smoke.digest(native_path), "bytes": native_path.stat().st_size}, "components": names}}}
        manifest = mirror / "tracks.json"
        self.sign({"schema_version": 1, "tracks": {"developer-preview": entry}}, manifest)
        args = argparse.Namespace(manifest=manifest, public_key=self.public, mirror=mirror, track="developer-preview", entry_digest=hashlib.sha256(smoke.encoded(entry)).hexdigest())
        return args, entry, native

    def test_verified_native_target_binds_every_component(self):
        args, entry, _ = self.fixture()
        with patch.object(smoke, "TRUST_KEY", self.public):
            actual, _, _, _, archives = smoke.verify(args)
            self.assertEqual(actual, entry)
            self.assertEqual(set(archives), set(entry["components"]))
            (args.mirror / "r1/agent.tar.gz").write_bytes(b"tampered")
            with self.assertRaisesRegex(ValueError, "artifact bytes"):
                smoke.verify(args)
            (args.mirror / "r1/agent.tar.gz").unlink()
            with self.assertRaisesRegex(smoke.Held, "missing a required artifact"):
                smoke.verify(args)

    def test_signature_and_entry_digest_fail_closed(self):
        args, _, _ = self.fixture()
        with patch.object(smoke, "TRUST_KEY", self.public):
            args.entry_digest = "0" * 64
            with self.assertRaisesRegex(ValueError, "frozen track entry"):
                smoke.verify(args)
        data = json.loads(args.manifest.read_bytes())
        data["signature"] = base64.b64encode(b"not a signature").decode()
        args.manifest.write_text(json.dumps(data))
        with self.assertRaisesRegex(ValueError, "signature"):
            smoke.envelope(args.manifest, self.public)

    def test_authorized_root_cannot_misbind_native_versions_or_membership(self):
        args, entry, _ = self.fixture()
        entry["components"]["agent"]["version"] = "different-version"
        self.sign({"schema_version": 1, "tracks": {args.track: entry}}, args.manifest)
        args.entry_digest = hashlib.sha256(smoke.encoded(entry)).hexdigest()
        with patch.object(smoke, "TRUST_KEY", self.public):
            with self.assertRaisesRegex(ValueError, "component differs"):
                smoke.verify(args)
            entry["components"]["agent"]["version"] = "0.1.4"
            entry["targets"][smoke.TARGET]["components"].remove("agent")
            self.sign({"schema_version": 1, "tracks": {args.track: entry}}, args.manifest)
            args.entry_digest = hashlib.sha256(smoke.encoded(entry)).hexdigest()
            with self.assertRaisesRegex(ValueError, "complete component set"):
                smoke.verify(args)

    def test_mirror_rejects_foreign_hosts_paths_and_symlinks(self):
        mirror = self.root / "mirror"
        mirror.mkdir()
        for uri in ["https://example.com/gethamster/system/releases/download/r1/x", "https://github.com/gethamster/other/releases/download/r1/x", "https://github.com/gethamster/system/releases/download/../x",
                    "https://dl.tryhamster.dev/releases/../x", "https://dl.tryhamster.dev/releases/r1/%2e%2e",
                    "https://dl.tryhamster.dev/releases/r1/x?token=private", "https://dl.tryhamster.dev/releases/r1/x#fragment",
                    "https://user@dl.tryhamster.dev/releases/r1/x", "https://dl.tryhamster.dev:443/releases/r1/x",
                    "http://dl.tryhamster.dev/releases/r1/x", "https://dl.tryhamster.dev/other/r1/x",
                    "https://dl.tryhamster.dev/releases/r1/nested/x"]:
            with self.assertRaises(ValueError):
                smoke.asset_path(mirror, uri)
        (mirror / "r1").symlink_to(self.root)
        with self.assertRaises(ValueError):
            smoke.asset_path(mirror, "https://github.com/gethamster/system/releases/download/r1/x")
        with self.assertRaises(ValueError):
            smoke.asset_path(mirror, "https://dl.tryhamster.dev/releases/r1/x")

    def test_r2_frozen_target_retains_signature_and_artifact_verification(self):
        args, entry, native = self.fixture()
        def relocate(pin):
            pin["uri"] = "https://dl.tryhamster.dev/releases/r1/" + pin["uri"].rsplit("/", 1)[1]
        relocate(native["catalog"])
        for pin in native["artifacts"].values():
            relocate(pin)
        native_path = args.mirror / "r1/native.json"
        self.sign(native, native_path)
        target_pin = entry["targets"][smoke.TARGET]["manifest"]
        relocate(target_pin)
        target_pin.update(sha256=smoke.digest(native_path), bytes=native_path.stat().st_size)
        for component in entry["components"].values():
            relocate(component["artifacts"][smoke.TARGET])
        self.sign({"schema_version": 1, "tracks": {args.track: entry}}, args.manifest)
        args.entry_digest = hashlib.sha256(smoke.encoded(entry)).hexdigest()
        with patch.object(smoke, "TRUST_KEY", self.public):
            actual, _, _, _, archives = smoke.verify(args)
            self.assertEqual(actual, entry)
            self.assertEqual(set(archives), set(entry["components"]))
            (args.mirror / "r1/agent.tar.gz").write_bytes(b"tampered")
            with self.assertRaisesRegex(ValueError, "artifact bytes"):
                smoke.verify(args)

    def test_owner_configuration_is_optional_for_installation(self):
        output = self.root / "generated"
        smoke.configuration(None, output)
        self.assertEqual(json.loads(output.read_text()), {"SYSTEM_CONFIG_INPUT_ONLY": "1"})
        source = self.root / "input"
        source.write_text("{}")
        source.chmod(0o600)
        smoke.configuration(source, output)
        self.assertEqual(json.loads(output.read_text()), {"SYSTEM_CONFIG_INPUT_ONLY": "1"})

    def test_owner_input_references_but_never_copies_credentials(self):
        owner = self.root / "external-owner.json"
        owner.write_text('{"secret":"private-material"}')
        owner.chmod(0o600)
        source, output = self.root / "input", self.root / "generated"
        source.write_text(json.dumps({"SYSTEM_AGENT_CHATGPT_ACCESS_FILE": str(owner)}))
        source.chmod(0o600)
        smoke.configuration(source, output)
        self.assertNotIn("private-material", output.read_text())
        self.assertEqual(json.loads(output.read_text())["SYSTEM_CONFIG_INPUT_ONLY"], "1")
        source.write_text(json.dumps({"OPENAI_API_KEY": "not-selected-provider"}))
        with self.assertRaises(ValueError):
            smoke.configuration(source, output)

    def test_status_rejects_wrong_flags_versions_and_unhealthy_services(self):
        _, entry, native = self.fixture()
        identity = "b" * 64
        status = {"track": "developer-preview", "manifest_digest": identity, "feature_flags": entry["feature_flags"], "pins": {}, "health": {"healthy": True}, "current": {"track": "developer-preview", "manifest_digest": identity, "catalog_sha256": native["catalog"]["sha256"], "artifacts": {name: pin["version"] for name, pin in native["artifacts"].items()}}}
        smoke.validate_status(status, entry, native, "developer-preview", identity)
        for key, value in [("feature_flags", {}), ("pins", {"agent": "override"}), ("health", {"healthy": False})]:
            with self.assertRaises(ValueError):
                smoke.validate_status({**status, key: value}, entry, native, "developer-preview", identity)

    def test_cleanup_refuses_foreign_state(self):
        state = self.root / "state"
        state.mkdir()
        (state / ".smoke-owner").write_text("another-task")
        with self.assertRaisesRegex(ValueError, "ownership"):
            smoke.cleanup(self.root / "never-run", state, "ours")
        self.assertTrue(state.exists())

    def test_reconciliation_uses_frozen_mirror_in_fresh_cli_processes(self):
        args, entry, native = self.fixture()
        args.state_dir = self.root / "new-state"
        args.port_offset = 10000
        current = {"track": args.track, "manifest_digest": args.entry_digest,
                   "feature_flags": entry["feature_flags"], "pins": {}, "health": {"healthy": True},
                   "current": {"track": args.track, "manifest_digest": args.entry_digest,
                               "catalog_sha256": native["catalog"]["sha256"],
                               "artifacts": {name: pin["version"] for name, pin in native["artifacts"].items()}}}
        names = json.loads((args.mirror / "r1/catalog.json").read_bytes())["profile"]["services"]
        responses = [None, None, None, current, {"completeSystem": True, "ready": True, "services": {name: {"ready": True} for name in names}},
                     None, {"services": {"studio": {"running": False}}}, None, None, current]
        with patch.object(smoke, "run", side_effect=responses) as runner, patch.object(smoke, "unregister_poller") as timer, patch.object(smoke, "owner_session", return_value=(object(), "http://127.0.0.1:27410")), patch.object(smoke, "check_features") as features:
            smoke.exercise(Path("/verified/system"), args, entry, native, args.mirror / "r1/catalog.json", self.root / "private-config")
        self.assertEqual(timer.call_count, 2)
        self.assertEqual(features.call_count, 2)
        calls = [call.args[0] for call in runner.call_args_list]
        poll = next(call for call in calls if "--poll" in call)
        self.assertEqual(poll[poll.index("--release-dir") + 1], args.mirror)
        self.assertTrue(any(call[1:3] == ["stop", "native"] for call in calls))
        self.assertTrue(any(call[1:3] == ["start", "native"] for call in calls))

    def test_ephemeral_owner_uses_normal_signup_and_effective_feature_api(self):
        state = self.root / "state/config/studio-identity"
        state.mkdir(parents=True)
        for name, data in [("backend.json", '{"STUDIO_PUBLIC_ORIGIN":"http://127.0.0.1:27410"}'), ("setup-token", "private-setup-capability")]:
            (state / name).write_text(data)
            (state / name).chmod(0o600)
        with patch.object(smoke, "request_json", side_effect=[{"setupAvailable": True, "setupTokenRequired": True, "loginToken": "login-binding"}, {}]) as request:
            client, origin = smoke.owner_session(self.root / "state", 27410)
        self.assertEqual(origin, "http://127.0.0.1:27410")
        signup = request.call_args_list[1]
        self.assertEqual(signup.args[2], "/auth/signup")
        self.assertEqual(signup.args[3]["setupToken"], "private-setup-capability")
        self.assertTrue(signup.args[3]["email"].endswith("@example.test"))
        self.assertGreaterEqual(len(signup.args[3]["password"]), 40)
        entry = {"feature_flags": {"studio.release-details": True, "unsupported": True}}
        response = {"track": "developer-preview", "manifest_digest": "a" * 64, "flags": {"studio.release-details": True}}
        with patch.object(smoke, "request_json", return_value=response):
            smoke.check_features(client, origin, entry, "developer-preview", "a" * 64)
        response["flags"]["unsupported"] = True
        with patch.object(smoke, "request_json", return_value=response):
            with self.assertRaisesRegex(ValueError, "feature defaults"):
                smoke.check_features(client, origin, entry, "developer-preview", "a" * 64)

    def test_unsupported_runner_holds_without_creating_installation(self):
        output, state = self.root / "result.json", self.root / "state"
        arguments = ["smoke", "--manifest", str(self.root / "missing-root"),
                     "--public-key", str(self.public), "--mirror", str(self.root),
                     "--state-dir", str(state), "--output", str(output),
                     "--config", str(self.root / "absent-credential"),
                     "--entry-digest", "a" * 64, "--track", "developer-preview"]
        with patch.object(sys, "argv", arguments), patch.object(smoke.platform, "system", return_value="Linux"):
            self.assertEqual(smoke.main(), 1)
        value = json.loads(output.read_bytes())
        self.assertEqual(value["status"], "held")
        self.assertEqual(value["checks"], [])
        self.assertFalse(state.exists())

    def test_existing_output_is_not_overwritten(self):
        output = self.root / "existing"
        output.write_bytes(b"retain")
        arguments = ["smoke", "--manifest", str(self.root / "unused"),
                     "--public-key", str(self.public), "--mirror", str(self.root),
                     "--state-dir", str(self.root / "state"), "--output", str(output),
                     "--config", str(self.root / "unused"),
                     "--entry-digest", "a" * 64, "--track", "developer-preview"]
        with patch.object(sys, "argv", arguments), patch("sys.stderr"):
            with self.assertRaises(SystemExit):
                smoke.main()
        self.assertEqual(output.read_bytes(), b"retain")


if __name__ == "__main__":
    unittest.main()
