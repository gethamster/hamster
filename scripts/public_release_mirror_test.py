#!/usr/bin/env python3
"""Focused contracts for public release mirroring and the POSIX installer."""
import base64
import hashlib
import importlib.util
import json
import contextlib
import io
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock


ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("public_mirror", ROOT / "scripts/mirror-public-releases.py")
mirror = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mirror)

# Example operator settings: the mirror reads its R2 destination and writer from these.
R2_SETTINGS = {"SYSTEM_R2_ACCOUNT_ID": "0123456789abcdef0123456789abcdef",
               "SYSTEM_R2_BUCKET": "example-downloads",
               "SYSTEM_R2_SECRET_PROJECT": "example-project",
               "SYSTEM_R2_SECRET_NAME": "example-r2-writer"}
os.environ.update(R2_SETTINGS)
R2 = {"account_id": R2_SETTINGS["SYSTEM_R2_ACCOUNT_ID"], "bucket": R2_SETTINGS["SYSTEM_R2_BUCKET"],
      "endpoint": f"https://{R2_SETTINGS['SYSTEM_R2_ACCOUNT_ID']}.r2.cloudflarestorage.com"}


def urllib_scheme(uri):
    return uri.split("://", 1)[0]


def artifact(uri, value):
    return {"uri": uri, "sha256": hashlib.sha256(value).hexdigest(), "bytes": len(value)}


OSS = "https://github.com/gethamster/oss-system/releases/download/"
RETIRED = "https://github.com/gethamster/system/releases/download/"


def update_envelope(release_id, catalog, artifacts):
    """A native update envelope as portable-native-release.py writes it (signature unchecked here)."""
    payload = {"schema_version": 1, "release_id": release_id, "platform": "darwin-arm64",
               "catalog": catalog, "artifacts": artifacts}
    return json.dumps({"schema_version": 1, "key_id": "system-release",
                       "payload": base64.b64encode(json.dumps(payload).encode()).decode(),
                       "signature": base64.b64encode(b"der").decode()}).encode()


def mac_release(tag="v2.0.0-mac.1", release_id="system-abc"):
    """A signed tracks catalog whose Mac target mixes new, older-tag and public-origin assets."""
    catalog_uri = f"{OSS}{tag}/system-native-local-darwin-arm64.json"
    helper = artifact(f"{OSS}{tag}/system-native-local-darwin-arm64-system-helper-1111.tar.gz", b"helper")
    older = artifact(f"{RETIRED}v1.0.0/system-native-local-darwin-arm64-postgres-2222.tar.gz", b"postgres")
    public = artifact(f"{mirror.PUBLIC_ORIGIN}/releases/v0.9/system-native-local-darwin-arm64-go-3333.tar.gz", b"go")
    envelope = update_envelope(tag, artifact(catalog_uri, b"catalog"),
                               {"system-helper": helper, "postgres": older, "go": public})
    manifest = artifact(f"{OSS}{tag}/system-update-local-darwin-arm64.json", envelope)
    catalog = {"tracks": {"developer-preview": {
        "release_id": release_id,
        "targets": {"local-darwin-arm64": {"components": ["go", "postgres", "system-helper"], "manifest": manifest}},
        "components": {"system-helper": {"artifacts": {"local-darwin-arm64": helper}}},
    }}}
    return catalog, {manifest["uri"]: envelope}


class MirrorPlanTests(unittest.TestCase):
    def plan(self, catalog, manifests):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            key, install = root / "key.pem", root / "install.sh"
            key.write_text("key")
            install.write_text("#!/bin/sh\n")
            return mirror.release_plan(catalog, b"catalog", b"signature", key, install, manifests)

    def test_direct_preview_writes_only_the_signed_channel(self):
        target, name = "local-linux-x86_64", "studio"
        old = {"schema_version": 1, "tracks": {"developer-preview": {
            "feature_flags": {}, "components": {name: {"artifacts": {target: artifact(
                mirror.PUBLIC_ORIGIN + "/releases/v1/studio.tar.gz", b"old")}}},
            "targets": {target: {"components": [name], "manifest": artifact(
                mirror.PUBLIC_ORIGIN + "/releases/v1/target.json", b"old-target")}},
        }}}
        next_value = json.loads(json.dumps(old))
        preview = next_value["tracks"]["developer-preview"]
        preview["components"][name]["artifacts"][target] = artifact(
            mirror.PUBLIC_ORIGIN + "/releases/components/studio/new.tar.gz", b"new")
        preview["components"][name]["target_revisions"] = {target: {
            "version": "v2", "source_commit": "a" * 40}}
        preview["targets"][target]["manifest"] = artifact(
            mirror.PUBLIC_ORIGIN + "/releases/v2/target.json", b"new-target")
        payload, signature = json.dumps(next_value).encode(), b"new-signature"
        uri = mirror.PUBLIC_ORIGIN + "/channels/tracks.json"
        storage = mock.Mock()
        storage.get.side_effect = [(json.dumps(old).encode(), "old-payload"), (b"old-signature", "old-sig")]
        with tempfile.TemporaryDirectory() as temporary, mock.patch.object(
                mirror, "verified_envelope", return_value=(old, None, None)):
            self.assertTrue(mirror.publish_direct_preview(
                storage, next_value, payload, signature, Path("unused"), Path(temporary)))
            self.assertEqual([(call.args[1], call.args[2], call.args[0].read_bytes())
                              for call in storage.put.call_args_list],
                             [(uri, "old-payload", payload), (uri + ".sig", "old-sig", signature)])
        next_value["tracks"]["early-release"] = {}
        self.assertFalse(mirror.direct_preview_point(old, next_value))

    def test_mac_target_publishes_everything_the_cli_reads_at_release_tag_paths(self):
        tag = "v2.0.0-mac.1"
        catalog, manifests = mac_release(tag)
        plan = self.plan(catalog, manifests)
        releases = {key: value for key, value in plan.items() if key.startswith("releases/")}
        # The CLI relocates GitHub asset URIs to releases/{tag}/{name} (portable_source.rs public_asset).
        self.assertEqual(sorted(releases), sorted([
            f"releases/{tag}/system-update-local-darwin-arm64.json",
            f"releases/{tag}/system-native-local-darwin-arm64.json",
            f"releases/{tag}/system-native-local-darwin-arm64-system-helper-1111.tar.gz",
            "releases/v1.0.0/system-native-local-darwin-arm64-postgres-2222.tar.gz",
            # The installer keeps reading the track-release copies.
            "releases/system-abc/system-update-local-darwin-arm64.json",
            "releases/system-abc/system-native-local-darwin-arm64-system-helper-1111.tar.gz",
        ]))
        manifest = releases[f"releases/{tag}/system-update-local-darwin-arm64.json"]
        self.assertEqual(manifest["body"], next(iter(manifests.values())))
        self.assertEqual(manifest["content_type"], "application/json")
        self.assertEqual(releases[f"releases/{tag}/system-native-local-darwin-arm64.json"]["source_uri"],
                         f"{OSS}{tag}/system-native-local-darwin-arm64.json")
        self.assertEqual(releases["releases/v1.0.0/system-native-local-darwin-arm64-postgres-2222.tar.gz"]["sha256"],
                         hashlib.sha256(b"postgres").hexdigest())

    def test_mac_target_manifest_must_be_present_pinned_and_self_consistent(self):
        catalog, manifests = mac_release()
        pin = catalog["tracks"]["developer-preview"]["targets"]["local-darwin-arm64"]["manifest"]
        with self.assertRaisesRegex(ValueError, "manifest bytes are required"):
            self.plan(catalog, {})
        with self.assertRaisesRegex(ValueError, "differ from the signed tracks pin"):
            self.plan(catalog, {pin["uri"]: manifests[pin["uri"]] + b" "})

        def repinned(envelope):
            changed = json.loads(json.dumps(catalog))
            changed["tracks"]["developer-preview"]["targets"]["local-darwin-arm64"]["manifest"] = artifact(
                pin["uri"], envelope)
            return changed, {pin["uri"]: envelope}

        payload = json.loads(base64.b64decode(json.loads(manifests[pin["uri"]])["payload"]))
        cases = (
            ("differs from its release tag", {**payload, "release_id": "v9"}),
            ("must be an asset of release", {**payload, "catalog": artifact(f"{OSS}v9/catalog.json", b"c")}),
            ("not a System release asset", {**payload, "artifacts": {
                "x": artifact("gs://private/releases/v2/x.tar.gz", b"x")}}),
            ("no catalog or artifacts", {key: value for key, value in payload.items() if key != "catalog"}),
        )
        for message, changed in cases:
            envelope = json.dumps({"schema_version": 1, "key_id": "system-release", "signature": "ZGVy",
                                   "payload": base64.b64encode(json.dumps(changed).encode()).decode()}).encode()
            with self.subTest(message=message), self.assertRaisesRegex(ValueError, message):
                self.plan(*repinned(envelope))

    def test_offline_plan_reads_staged_manifests_without_downloading(self):
        catalog, manifests = mac_release()
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            private, public, install = root / "private.pem", root / "public.pem", root / "install.sh"
            install.write_text("#!/bin/sh\n")
            subprocess.run(["openssl", "ecparam", "-name", "prime256v1", "-genkey", "-noout", "-out", private],
                           check=True, capture_output=True)
            subprocess.run(["openssl", "pkey", "-in", private, "-pubout", "-out", public],
                           check=True, capture_output=True)
            payload = json.dumps(catalog).encode()
            signature = subprocess.check_output(["openssl", "dgst", "-sha256", "-sign", private], input=payload)
            envelope = root / "tracks.json"
            envelope.write_text(json.dumps({"schema_version": 1, "key_id": "test",
                                            "payload": base64.b64encode(payload).decode(),
                                            "signature": base64.b64encode(signature).decode()}))
            staged = root / "staged"
            staged.mkdir()
            (staged / "system-update-local-darwin-arm64.json").write_bytes(next(iter(manifests.values())))
            output = io.StringIO()
            with mock.patch.object(mirror, "download", side_effect=AssertionError("no network in a dry run")), \
                 mock.patch.object(mirror, "s3_request", side_effect=AssertionError("no writes in a dry run")), \
                 mock.patch.object(sys, "argv", ["mirror", "--envelope", str(envelope), "--public-key", str(public),
                                                 "--install-script", str(install), "--manifest-dir", str(staged),
                                                 "--plan"]), \
                 contextlib.redirect_stdout(output):
                mirror.main()
            # Two tracks on different releases: each manifest is read from its tag folder.
            other, other_manifests = mac_release("v1.9.0-mac.1", "system-older")
            catalog["tracks"]["general-release"] = other["tracks"]["developer-preview"]
            payload = json.dumps(catalog).encode()
            signature = subprocess.check_output(["openssl", "dgst", "-sha256", "-sign", private], input=payload)
            envelope.write_text(json.dumps({"schema_version": 1, "key_id": "test",
                                            "payload": base64.b64encode(payload).decode(),
                                            "signature": base64.b64encode(signature).decode()}))
            (staged / "v1.9.0-mac.1").mkdir()
            (staged / "v1.9.0-mac.1" / "system-update-local-darwin-arm64.json").write_bytes(
                next(iter(other_manifests.values())))
            both = io.StringIO()
            with mock.patch.object(mirror, "download", side_effect=AssertionError("no network in a dry run")), \
                 mock.patch.object(sys, "argv", ["mirror", "--envelope", str(envelope), "--public-key", str(public),
                                                 "--install-script", str(install), "--manifest-dir", str(staged),
                                                 "--plan"]), \
                 contextlib.redirect_stdout(both):
                mirror.main()
            self.assertIn("releases/v1.9.0-mac.1/system-native-local-darwin-arm64.json", json.loads(both.getvalue()))
            (staged / "system-update-local-darwin-arm64.json").unlink()
            with mock.patch.object(sys, "argv", ["mirror", "--envelope", str(envelope), "--public-key", str(public),
                                                 "--install-script", str(install), "--manifest-dir", str(staged),
                                                 "--plan"]), \
                 self.assertRaisesRegex(ValueError, "staged manifest .* is missing"):
                mirror.main()
        self.assertIn("releases/v2.0.0-mac.1/system-native-local-darwin-arm64.json", json.loads(output.getvalue()))

    def test_writer_secret_is_bound_to_the_public_bucket(self):
        valid = {
            "account_id": R2["account_id"],
            "access_key_id": "access",
            "secret_access_key": "secret",
            "bucket": R2["bucket"],
            "endpoint": R2["endpoint"],
        }
        with mock.patch.object(mirror.subprocess, "check_output", return_value=json.dumps(valid)):
            self.assertEqual(mirror.credentials(), valid)
        for name, value in (("bucket", "another-bucket"), ("endpoint", "https://other.example")):
            with self.subTest(name=name), mock.patch.object(
                    mirror.subprocess, "check_output", return_value=json.dumps({**valid, name: value})):
                with self.assertRaisesRegex(ValueError, "unexpected account or bucket"):
                    mirror.credentials()
        for name in R2_SETTINGS:
            with self.subTest(missing=name), mock.patch.dict(os.environ, {name: ""}), \
                 mock.patch.object(mirror.subprocess, "check_output") as read:
                with self.assertRaisesRegex(ValueError, name):
                    mirror.credentials()
                read.assert_not_called()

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
            plan = mirror.release_plan(catalog, b"catalog", b"signature", key, install, {})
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
                mirror.release_plan(catalog, b"catalog", b"signature", key, install, {})

    def test_real_catalog_shapes_plan_without_containers_or_collisions(self):
        import track_catalog
        environment = {"SYSTEM_ARTIFACT_BUCKET": "example-system-artifacts",
                       "SYSTEM_PROJECT_ID": "example-project", "SYSTEM_INSTANCE_ID": "hamster"}
        with mock.patch.dict(os.environ, environment):
            catalog = track_catalog.load(ROOT / "distribution/tracks.json")
        schemes = {urllib_scheme(source["uri"]) for entry in catalog["tracks"].values()
                   for source in [target["manifest"] for target in entry["targets"].values()]
                   + [artifact for component in entry["components"].values()
                      for artifact in component["artifacts"].values()]}
        self.assertEqual(schemes, {"gs", "https", "oci"})
        # The real Mac manifests live on GitHub; stand in a signed manifest with the same identity.
        manifests = {}
        for entry in catalog["tracks"].values():
            for name, target in entry["targets"].items():
                asset = mirror.approved_release_asset(target["manifest"]["uri"])
                if mirror.PORTABLE_TARGET.fullmatch(name) and asset is not None:
                    tag = asset[0]
                    envelope = update_envelope(tag, artifact(
                        f"{OSS}{tag}/system-native-local-darwin-arm64.json", b"catalog"), {})
                    target["manifest"] = artifact(target["manifest"]["uri"], envelope)
                    manifests[target["manifest"]["uri"]] = envelope
        self.assertTrue(manifests)
        plan = self.plan(catalog, manifests)
        tags = {mirror.approved_release_asset(uri)[0] for uri in manifests}
        self.assertTrue(all(f"releases/{tag}/system-native-local-darwin-arm64.json" in plan for tag in tags))
        release_ids = {entry["release_id"] for entry in catalog["tracks"].values()}
        releases = {name: value for name, value in plan.items()
                    if name.startswith("releases/") and name.split("/")[1] in release_ids}
        expected = {(entry["release_id"], source["uri"])
                    for entry in catalog["tracks"].values()
                    for source in [target["manifest"] for target in entry["targets"].values()]
                    + [artifact for component in entry["components"].values()
                       for artifact in component["artifacts"].values()]
                    if urllib_scheme(source["uri"]) != "oci"}
        self.assertEqual({(name.split("/")[1], value["source_uri"])
                          for name, value in releases.items()}, expected)
        self.assertFalse(any(value["source_uri"].startswith("oci://") for value in releases.values()))
        self.assertTrue({urllib_scheme(value["source_uri"]) for value in releases.values()} <= {"gs", "https"})

    def test_unknown_artifact_schemes_still_fail_closed(self):
        catalog = {"tracks": {"general-release": {"release_id": "v1", "targets": {}, "components": {
            "one": {"artifacts": {"local-linux-x86_64": artifact("ftp://host/system.tar.gz", b"one")}}}}}}
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            key, install = root / "key.pem", root / "install.sh"
            key.write_text("key")
            install.write_text("script")
            with self.assertRaisesRegex(ValueError, "not a downloadable object"):
                mirror.release_plan(catalog, b"catalog", b"signature", key, install, {})

    def test_gcs_commands_cannot_write(self):
        for command in (
            ["gcloud", "storage", "cp", "local.bin", "gs://bucket/object"],
            ["gcloud", "storage", "cp", "gs://bucket/source", "gs://bucket/object"],
            ["gcloud", "storage", "rm", "gs://bucket/object"],
            ["gcloud", "storage", "mv", "gs://bucket/source", "gs://bucket/object"],
        ):
            with self.subTest(command=command), self.assertRaisesRegex(ValueError, "GCS"):
                mirror.require_gcs_read(command)

    def test_accepted_channel_mirror_never_promotes_or_writes_gcs(self):
        artifact_bytes = b"signed artifact"
        catalog = {"tracks": {"general-release": {
            "release_id": "v1",
            "targets": {},
            "components": {"system-helper": {"artifacts": {"local-linux-x86_64": artifact(
                "gs://test-system-artifacts/releases/v1/system.tar.gz", artifact_bytes)}}},
        }}}
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            private, public, install = root / "private.pem", root / "public.pem", root / "install.sh"
            install.write_text("#!/bin/sh\n")
            subprocess.run(["openssl", "ecparam", "-name", "prime256v1", "-genkey", "-noout", "-out", private],
                           check=True, capture_output=True)
            subprocess.run(["openssl", "pkey", "-in", private, "-pubout", "-out", public],
                           check=True, capture_output=True)
            payload = json.dumps(catalog).encode()
            signature = subprocess.check_output(["openssl", "dgst", "-sha256", "-sign", private], input=payload)
            envelope = json.dumps({"schema_version": 1, "key_id": "test",
                                   "payload": base64.b64encode(payload).decode(),
                                   "signature": base64.b64encode(signature).decode()}).encode()
            commands = []
            real_run = subprocess.run

            def check_output(command, **kwargs):
                commands.append(command)
                if command[:3] == ["gcloud", "storage", "cat"]:
                    return envelope
                if command[:3] == ["gcloud", "secrets", "versions"]:
                    return json.dumps({
                        "account_id": R2["account_id"], "access_key_id": "access",
                        "secret_access_key": "secret", "bucket": R2["bucket"],
                        "endpoint": R2["endpoint"],
                    })
                raise AssertionError(command)

            def run(command, **kwargs):
                commands.append(command)
                if command[0] == "openssl":
                    return real_run(command, **kwargs)
                if command[:3] == ["gcloud", "storage", "cp"]:
                    mirror.require_gcs_read(command)
                    Path(command[4]).write_bytes(artifact_bytes)
                    return subprocess.CompletedProcess(command, 0)
                raise AssertionError(command)

            uploaded = []
            with mock.patch.object(mirror.subprocess, "check_output", side_effect=check_output), \
                 mock.patch.object(mirror.subprocess, "run", side_effect=run), \
                 mock.patch.object(mirror, "s3_request", side_effect=lambda *args, **kwargs: uploaded.append(args) or 200), \
                 mock.patch.object(sys, "argv", ["mirror", "--from-accepted-channel", "--public-key", str(public),
                                                 "--install-script", str(install)]), \
                 mock.patch.dict(os.environ, {"SYSTEM_PROJECT_ID": "test-platform",
                                              "SYSTEM_ARTIFACT_BUCKET": "test-system-artifacts"}):
                with contextlib.redirect_stdout(io.StringIO()):
                    mirror.main()
        self.assertIn(("gcloud", "storage", "cat", "gs://test-system-artifacts/channels/tracks.json"),
                      [tuple(command[:4]) for command in commands])
        self.assertIn("releases/v1/system.tar.gz", [call[2] for call in uploaded])
        self.assertTrue({"channels/tracks.json", "channels/tracks.json.sig", "keys/release-public-key.pem", "install.sh"}
                        .issubset({call[2] for call in uploaded}))
        for command in commands:
            self.assertNotIn(command[2] if len(command) > 2 else "", {"rm", "mv", "rsync", "cycle", "sign"})
            self.assertFalse(any(str(argument).startswith("gs://") and command[2:3] == ["cp"] and index > 3
                                 for index, argument in enumerate(command)))
            self.assertFalse(any(name in command for name in (
                "release-track-automation.py", "publish-tracks.py", "gh")))

    def test_retired_repository_assets_are_read_from_hamster(self):
        retired = "https://github.com/gethamster/system/releases/download/v0.1.18-naming.1/bridge.tar.gz"
        renamed = "https://github.com/gethamster/oss-system/releases/download/v0.1.18-naming.1/bridge.tar.gz"
        current = "https://github.com/gethamster/hamster/releases/download/v0.1.18-naming.1/bridge.tar.gz"
        self.assertEqual(mirror.release_asset_url(retired), current)
        self.assertEqual(mirror.release_asset_url(renamed), current)
        self.assertEqual(mirror.release_asset_url(current), current)
        self.assertEqual(mirror.release_asset_url("gs://bucket/releases/v1/bridge.tar.gz"),
                         "gs://bucket/releases/v1/bridge.tar.gz")
        self.assertIsNone(mirror.github_release_asset("https://example.com/a/b/releases/download/v1/x"))
        self.assertEqual(mirror.github_release_asset(current),
                         ("gethamster/hamster", "v0.1.18-naming.1", "bridge.tar.gz"))
        self.assertEqual(mirror.approved_release_asset(renamed), ("v0.1.18-naming.1", "bridge.tar.gz"))

    def github_download(self, release_assets, redirect=True):
        """Run download() against fake GitHub API and signed-storage responses."""
        requests = []

        class Body:
            def __init__(self, data):
                self.data, self.sent = data, False

            def __enter__(self):
                return self

            def __exit__(self, *args):
                return False

            def read(self, _size=-1):
                if self.sent:
                    return b""
                self.sent = True
                return self.data

        def open_request(request, follow=True):
            requests.append((request.full_url, request.get_header("Authorization"),
                             request.get_header("Accept"), follow))
            if request.full_url.endswith("/releases/tags/v1"):
                return Body(json.dumps({"assets": release_assets}).encode())
            if "/releases/assets/" in request.full_url:
                if redirect:
                    raise mirror.urllib.error.HTTPError(
                        request.full_url, 302, "Found", {"Location": "https://storage.example/signed"}, None)
                return Body(b"asset")
            if request.full_url == "https://storage.example/signed":
                return Body(b"asset")
            raise AssertionError(request.full_url)

        mirror._release_assets.clear()
        retired = "https://github.com/gethamster/system/releases/download/v1/bridge.tar.gz"
        with tempfile.TemporaryDirectory() as temporary, \
             mock.patch.object(mirror, "open_request", side_effect=open_request), \
             mock.patch.dict(os.environ, {"PUBLIC_MIRROR_GH_TOKEN": "workflow-token"}):
            destination = Path(temporary) / "bridge.tar.gz"
            try:
                mirror.download(retired, destination)
            finally:
                content = destination.read_bytes() if destination.exists() else None
        return requests, content

    def test_private_release_assets_use_the_api_and_never_send_the_token_to_storage(self):
        requests, content = self.github_download([{"name": "bridge.tar.gz", "id": 42}])
        self.assertEqual(content, b"asset")
        self.assertEqual([url for url, *_ in requests], [
            "https://api.github.com/repos/gethamster/hamster/releases/tags/v1",
            "https://api.github.com/repos/gethamster/hamster/releases/assets/42",
            "https://storage.example/signed"])
        self.assertEqual([auth for _, auth, *_ in requests], ["Bearer workflow-token", "Bearer workflow-token", None])
        self.assertEqual(requests[1][2], "application/octet-stream")
        self.assertFalse(requests[1][3])

    def test_missing_asset_and_http_failures_name_the_failing_uri(self):
        with self.assertRaisesRegex(RuntimeError, "cannot download https://github.com/gethamster/hamster/"
                                                  "releases/download/v1/bridge.tar.gz.*no asset named bridge.tar.gz"):
            self.github_download([{"name": "other.tar.gz", "id": 1}])
        with mock.patch.object(mirror, "open_request", side_effect=mirror.urllib.error.HTTPError(
                "u", 404, "Not Found", {}, None)), mock.patch.dict(os.environ, {"PUBLIC_MIRROR_GH_TOKEN": "t"}):
            mirror._release_assets.clear()
            with tempfile.TemporaryDirectory() as temporary, self.assertRaisesRegex(
                    RuntimeError, "cannot download https://github.com/gethamster/hamster/releases/download/v9/x.gz.*404"):
                mirror.download("https://github.com/gethamster/oss-system/releases/download/v9/x.gz",
                                Path(temporary) / "x.gz")

    def test_install_script_is_uploaded_as_a_shell_script(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            key, install = root / "key.pem", root / "install.sh"
            key.write_text("key")
            install.write_text("#!/bin/sh\n")
            plan = mirror.release_plan({"tracks": {"general-release": {
                "release_id": "v1", "targets": {}, "components": {}}}}, b"catalog", b"sig", key, install, {})
        self.assertEqual(plan["install.sh"]["content_type"], "text/x-shellscript")
        captured = {}

        def urlopen(request, timeout):
            captured["content_type"] = request.get_header("Content-type")

            class Response:
                status = 200

                def __enter__(self):
                    return self

                def __exit__(self, *args):
                    return False

            return Response()

        with mock.patch.object(mirror.urllib.request, "urlopen", side_effect=urlopen):
            mirror.s3_request({"account_id": R2["account_id"], "access_key_id": "access",
                               "secret_access_key": "secret", "bucket": R2["bucket"],
                               "endpoint": R2["endpoint"]}, "PUT", "install.sh", b"#!/bin/sh\n",
                              content_type=plan["install.sh"]["content_type"])
        self.assertEqual(captured["content_type"], "text/x-shellscript")

    def test_json_objects_are_uploaded_as_json(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            key, install = root / "key.pem", root / "install.sh"
            key.write_text("key")
            install.write_text("#!/bin/sh\n")
            plan = mirror.release_plan({"tracks": {"general-release": {
                "release_id": "v1", "components": {}, "targets": {"linux-amd64": {"manifest": {
                    "uri": "https://example.test/target.json", "sha256": "0" * 64, "bytes": 1}}}}}},
                b"catalog", b"sig", key, install, {})
        json_keys = [name for name in plan if name.endswith(".json")]
        self.assertEqual(sorted(json_keys), ["channels/tracks.json", "releases/v1/target.json"])
        for name in json_keys:
            self.assertEqual(plan[name]["content_type"], "application/json", name)
        self.assertNotIn("content_type", plan["channels/tracks.json.sig"])
        self.assertNotIn("content_type", plan["keys/release-public-key.pem"])

    def test_channel_pointer_is_uploaded_after_every_release_object(self):
        plan = {key: {"body": b"x"} for key in (
            "channels/tracks.json", "channels/tracks.json.sig", "keys/key.pem", "install.sh",
            "releases/v1/target.json", "releases/v1/system.tar.gz")}
        puts = []

        def s3_request(config, method, key, *args):
            if method == "PUT":
                puts.append(key)
            return 404 if method == "HEAD" else 200

        with mock.patch.object(mirror, "s3_request", side_effect=s3_request):
            mirror.publish({}, plan)
        self.assertEqual(puts[:2], ["releases/v1/system.tar.gz", "releases/v1/target.json"])
        self.assertEqual(puts[-2:], ["channels/tracks.json", "channels/tracks.json.sig"])

    def test_installer_checksum_verifies_archive_bytes(self):
        script = (ROOT / "distribution/install.sh").read_text()
        blocks = [part.split("\nPYTHON", 1)[0] for part in script.split("<<'PYTHON'\n")[1:]]
        payload = b"system binary" * 1000
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "archive"
            path.write_bytes(payload)
            with mock.patch.object(sys, "argv", ["checksum", str(path), hashlib.sha256(payload).hexdigest(),
                                                  str(len(payload))]):
                exec(blocks[-1], {})


class InstallerBootstrapTests(unittest.TestCase):
    def select(self, target, digest, track="general-release"):
        script = (ROOT / "distribution/install.sh").read_text()
        block = next(part.split("\nPYTHON", 1)[0] for part in script.split("<<'PYTHON'\n")[1:]
                     if 'catalog, track, target, platform, origin' in part)
        selected = {"uri": mirror.PUBLIC_ORIGIN + "/releases/old/helper.tar.gz",
                    "bytes": 123, "sha256": digest}
        with tempfile.TemporaryDirectory() as temporary:
            catalog = Path(temporary) / "tracks.json"
            catalog.write_text(json.dumps({"tracks": {track: {"components": {
                "system-helper": {"artifacts": {target: selected}}}}}}))
            output = io.StringIO()
            with mock.patch.object(sys, "argv", ["select", str(catalog), track, target,
                                                  "test-platform", mirror.PUBLIC_ORIGIN]), contextlib.redirect_stdout(output):
                exec(block, {})
            return output.getvalue().splitlines()

    def test_historical_readers_bootstrap_with_fixed_p384_reader_without_preview(self):
        source = '8fddc45cc3bf3804e07dd4f6d96b90ab7780e167'
        readers = {
            'local-linux-x86_64': ((
                '35d73d808a2d5b8a7927b9b539d6bfd9550746ee814bce074dab8f3a2f88aaa8',
                'ecd1c1875b4f2599670f6c6b0fc8cfcd84433bd0cc13ac6bbad5d5a49729007f',
                '63dd8942c066040eae1b5654250feb46df12d4330318c442b3b447f4c36c338b',
                'fc5b4898ccf9cc98dcd9d77b9b33ae81e9fc02ac3aad803c298ad00597142d17',
            ), '6ae0e97538470ed0801d4d2d1839d67af90f02837c1783d05e5c54b981a33bb9', 6899442),
            'local-darwin-arm64': ((
                'f3528b425cde5d3e15346842aa8f76a6687a007b5f06b68d033567ebb3facdd8',
                '22720b8e0bb7d72c34085b54f359a0e337d8510b3f4ac498904535dc783237c2',
                'fc5fc4c56878978a953467983c447ca549a075c437538a99e5b0f255328e18d5',
                '3af01a02d5cec57b734a7ebd9a8dcd7127575f363e9f195ae4594dfa148ad7ff',
            ), '96d848958df57954ff0a532a2778831e32530bc47d65f0fc7c7e2b69fff0a63e', 5810795),
        }
        for target, (superseded, fixed, size) in readers.items():
            for track in ("general-release", "early-release", "developer-preview"):
                for digest in superseded:
                    with self.subTest(target=target, track=track, digest=digest):
                        result = self.select(target, digest, track)
                        self.assertEqual(result[1], fixed)
                        self.assertIn(f"/{source}/", result[0])
                        self.assertEqual(result[2], str(size))

    def test_other_signed_helpers_keep_their_exact_track_selection(self):
        for target in ("local-linux-x86_64", "local-darwin-arm64", "local-linux-arm64"):
            result = self.select(target, "a" * 64)
            self.assertEqual(result[:3], [mirror.PUBLIC_ORIGIN + "/releases/old/helper.tar.gz", "a" * 64, "123"])


class InstallerSignatureTests(unittest.TestCase):
    def test_installer_accepts_only_p384_and_rejects_legacy_signatures_and_trust(self):
        script = (ROOT / 'distribution/install.sh').read_text()
        block = next(part.split('\nPYTHON', 1)[0] for part in script.split("<<'PYTHON'\n")[1:]
                     if "pattern = re.compile" in part)
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            payload = root / 'tracks.json'
            payload.write_bytes(b'{"schema_version":1,"tracks":{}}')
            public = root / 'release-public-key.pem'
            signatures, keys = [], []
            for curve, digest in [('prime256v1', 'sha256'), ('secp384r1', 'sha384')]:
                key, pem, signature = (root / (curve + suffix) for suffix in ('.key', '.pem', '.sig'))
                subprocess.run(['openssl', 'ecparam', '-name', curve, '-genkey', '-noout', '-out', str(key)], check=True, capture_output=True)
                subprocess.run(['openssl', 'pkey', '-in', str(key), '-pubout', '-out', str(pem)], check=True, capture_output=True)
                subprocess.run(['openssl', 'dgst', '-' + digest, '-sign', str(key), '-out', str(signature), str(payload)], check=True, capture_output=True)
                signatures.append(signature.read_bytes())
                keys.append(pem.read_bytes())
            public.write_bytes(keys[1])
            (root / 'tracks.json.sig').write_bytes(signatures[1])
            with mock.patch.object(sys, 'argv', ['verify', str(root)]):
                exec(block, {})
            (root / 'tracks.json.sig').write_bytes(signatures[0])
            with mock.patch.object(sys, 'argv', ['verify', str(root)]), self.assertRaises(SystemExit):
                exec(block, {})
            for legacy_trust in (keys[0], b''.join(keys)):
                public.write_bytes(legacy_trust)
                with mock.patch.object(sys, 'argv', ['verify', str(root)]), self.assertRaises(SystemExit):
                    exec(block, {})
            (root / 'tracks.json.sig').write_bytes(signatures[0])
            public.write_bytes(keys[0] + b'not a public key')
            with mock.patch.object(sys, 'argv', ['verify', str(root)]), self.assertRaises(SystemExit):
                exec(block, {})
            public.write_bytes(keys[1])
            (root / 'tracks.json.sig').write_bytes(signatures[1])
            payload.write_bytes(b'tampered')
            with mock.patch.object(sys, 'argv', ['verify', str(root)]), self.assertRaises(SystemExit):
                exec(block, {})


class InstallScriptTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.bin = self.root / "bin"
        self.bin.mkdir()
        (self.root / "home").mkdir()
        self.log = self.root / "urls"
        self.catalog = self.root / "catalog.json"
        self.archive = self.root / "system.tar.gz"
        payload = (b'#!/bin/sh\nif [ -n "$FAKE_SYSTEM_FAILS" ]; then echo "$FAKE_SYSTEM_FAILS" >&2; exit 1; fi\n'
                   b'if [ "$1" = --version ]; then echo "system ${FAKE_SYSTEM_VERSION:-0.1.12}"; exit 0; fi\n'
                   b'printf "%s\\n" "$*" >> "$0.args"\n')
        archive_root = self.root / "archive"
        (archive_root / "bin").mkdir(parents=True)
        (archive_root / "bin/system").write_bytes(payload)
        subprocess.run(["tar", "-czf", str(self.archive), "-C", str(archive_root), "bin"], check=True)
        content = self.archive.read_bytes()
        self.catalog.write_text(json.dumps({"tracks": {
            "general-release": {"release_id": "general-v1", "components": {"system-helper": {"artifacts": {
                "local-linux-x86_64": artifact(OSS + "v1.0.0/system.tar.gz", content)}}}},
            "early-release": {"release_id": "early-v2", "components": {"system-helper": {"artifacts": {
                "local-linux-x86_64": artifact(OSS + "v2.0.0/system.tar.gz", content)}}}},
        }}))
        self.command("uname", """#!/bin/sh
if [ "$1" = -s ]; then echo "$SUPABUILD_TEST_UNAME_S"; elif [ "$1" = -r ]; then echo "${SUPABUILD_TEST_UNAME_R:-$SUPABUILD_TEST_UNAME_M}"; else echo "$SUPABUILD_TEST_UNAME_M"; fi
""")
        self.command("openssl", "#!/bin/sh\nif [ \"$1\" = pkey ]; then echo 'ASN1 OID: secp384r1'; fi\nexit 0\n")
        self.command("xcode-select", "#!/bin/sh\nexit 0\n")
        self.command("curl", """#!/bin/sh
while [ "$#" -gt 0 ]; do
  case "$1" in
    -o) out=$2; shift 2 ;;
    --max-time|--max-filesize) shift 2 ;;
    --*) shift ;;
    *) url=$1; shift ;;
  esac
done
printf '%s\\n' "$url" >> "$SUPABUILD_TEST_URLS"
case "$url" in
  */channels/tracks.json) cp "$SUPABUILD_TEST_CATALOG" "$out" ;;
  */channels/tracks.json.sig) printf 'fixture-signature' >"$out" ;;
  */releases/*|*/components/*) cp "$SUPABUILD_TEST_ARCHIVE" "$out" ;;
  *) exit 1 ;;
esac
""")

    def command(self, name, body):
        path = self.bin / name
        path.write_text(body)
        path.chmod(0o755)

    def run_install(self, *args, system="Linux", machine="x86_64", **extra):
        environment = {
            "SYSTEM_SKIP_INSTALL": "1",
            **extra,
            "PATH": str(self.bin) + os.pathsep + os.defpath,
            "SUPABUILD_TEST_UNAME_S": system,
            "SUPABUILD_TEST_UNAME_M": machine,
            "SUPABUILD_TEST_URLS": str(self.log),
            "SUPABUILD_TEST_CATALOG": str(self.catalog),
            "SUPABUILD_TEST_ARCHIVE": str(self.archive),
            "HOME": str(self.root / "home"),
            "TMPDIR": str(self.root),
        }
        return subprocess.run(["sh", str(ROOT / "distribution/install.sh"), *args], text=True,
                              capture_output=True, env=environment, start_new_session=True)

    def test_track_selects_its_exact_release(self):
        result = self.run_install("--track", "early-release")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("/releases/v2.0.0/system.tar.gz", self.log.read_text())
        self.assertTrue((self.root / "home/.local/bin/system").is_file())

    def test_a_mistyped_track_is_told_the_catalog_has_no_such_track(self):
        result = self.run_install(SYSTEM_SKIP_INSTALL="", SYSTEM_SKIP_DOCKER_CHECK="1", SYSTEM_TRACK="early")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("install: the release catalog has no track 'early'; it has early-release, general-release.", result.stderr)
        self.assertNotIn("has no build for", result.stderr)
        self.assertNotIn("/releases/", self.log.read_text())

    def test_a_second_install_replaces_the_program_while_it_runs(self):
        prefix = self.root / "prefix"
        (prefix / "bin").mkdir(parents=True)
        program = prefix / "bin/system"
        shutil.copy("/bin/sleep", program)
        if sys.platform == "darwin":  # macOS kills a copy that keeps Apple's signature.
            subprocess.run(["codesign", "--force", "--sign", "-", str(program)], check=True, capture_output=True)
        running = subprocess.Popen([str(program), "30"])
        self.addCleanup(running.wait)
        self.addCleanup(running.kill)
        before = program.stat().st_ino
        result = self.run_install(SYSTEM_PREFIX=str(prefix), SYSTEM_SKIP_LANDLOCK_CHECK="1")
        self.assertEqual(result.returncode, 0, result.stderr)
        # A new file took the name; the running program keeps the one it started from.
        self.assertNotEqual(program.stat().st_ino, before)
        self.assertIsNone(running.poll())
        self.assertTrue(program.read_bytes().startswith(b"#!/bin/sh"))
        self.assertEqual(program.stat().st_mode & 0o777, 0o755)
        self.assertEqual(os.listdir(prefix / "bin"), ["system"])

    def test_the_program_is_installed_whatever_was_there_before(self):
        def nothing(folder):
            folder.mkdir(parents=True)

        def link(folder):
            folder.mkdir(parents=True)
            (self.root / "elsewhere").write_text("old")
            (folder / "system").symlink_to(self.root / "elsewhere")

        def closed_folder(folder):
            folder.mkdir(parents=True)
            (folder / "system").write_text("old")
            folder.chmod(0o555)
            self.addCleanup(folder.chmod, 0o755)

        for before in (nothing, link, closed_folder):
            with self.subTest(before=before.__name__):
                prefix = self.root / before.__name__
                before(prefix / "bin")
                result = self.run_install(SYSTEM_PREFIX=str(prefix), SYSTEM_SKIP_LANDLOCK_CHECK="1")
                self.assertEqual(result.returncode, 0, result.stderr)
                program = prefix / "bin/system"
                self.assertFalse(program.is_symlink())
                self.assertTrue(program.read_bytes().startswith(b"#!/bin/sh"))
                self.assertEqual(program.stat().st_mode & 0o777, 0o755)
                self.assertEqual(os.listdir(prefix / "bin"), ["system"])
        self.assertEqual((self.root / "elsewhere").read_text(), "old")

    @unittest.skipIf(os.geteuid() == 0, "root writes to a closed folder")
    def test_a_folder_that_takes_no_program_says_so(self):
        folder = self.root / "prefix/bin"
        folder.mkdir(parents=True)
        folder.chmod(0o555)
        self.addCleanup(folder.chmod, 0o755)
        result = self.run_install(SYSTEM_PREFIX=str(folder.parent), SYSTEM_SKIP_LANDLOCK_CHECK="1")
        self.assertEqual(result.returncode, 1)
        self.assertIn(f"{folder}/system", result.stderr)
        self.assertIn("Permission denied", result.stderr)
        self.assertEqual(os.listdir(folder), [])

    def test_a_folder_in_the_programs_place_stops_the_install(self):
        for linked in (False, True):
            with self.subTest(linked=linked):
                prefix = self.root / f"prefix-{linked}"
                program = prefix / "bin/system"
                folder = self.root / "elsewhere" if linked else program
                folder.mkdir(parents=True)
                if linked:
                    program.parent.mkdir(parents=True)
                    program.symlink_to(folder)
                result = self.run_install(SYSTEM_PREFIX=str(prefix), SYSTEM_SKIP_LANDLOCK_CHECK="1")
                self.assertEqual(result.returncode, 1)
                self.assertEqual(result.stderr, f"install: {program} is a folder; move it away, "
                                                "then run this installer again.\n")
                self.assertEqual(os.listdir(prefix / "bin"), ["system"])
                self.assertEqual(os.listdir(folder), [])

    def test_a_copy_that_still_finds_the_program_busy_names_what_holds_it(self):
        prefix = self.root / "prefix"
        for error, told in (
                ("Text file busy", f"install: {prefix}/bin/system is in use by a running system command "
                 "(an install that has not finished, or an update check); wait for it to finish, "
                 "then run this installer again.\n"),
                ("No space left on device", "mv: No space left on device\n")):
            with self.subTest(error=error):
                self.command("mv", f"#!/bin/sh\necho 'mv: {error}' >&2\nexit 1\n")
                result = self.run_install(SYSTEM_PREFIX=str(prefix), SYSTEM_SKIP_LANDLOCK_CHECK="1")
                self.assertEqual(result.returncode, 1)
                self.assertEqual(result.stderr, told)
                self.assertEqual(os.listdir(prefix / "bin"), [])

    def test_environment_selects_track_and_prefix_and_names_the_product(self):
        prefix = self.root / "prefix"
        result = self.run_install(SYSTEM_TRACK="early-release", SYSTEM_PREFIX=str(prefix))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("/releases/v2.0.0/system.tar.gz", self.log.read_text())
        self.assertTrue((prefix / "bin/system").is_file())
        self.assertIn(f"Installed the system CLI for linux-amd64 at {prefix}/bin/system", result.stdout)
        self.assertIn(f"Added {prefix}/bin to your PATH in ", result.stdout)
        self.assertIn(f"or run {prefix}/bin/system now", result.stdout)
        self.assertNotIn("supabuild", (ROOT / "distribution/install.sh").read_text().lower())

    def test_path_line_is_added_once_to_the_shell_profile(self):
        prefix = self.root / "prefix"
        for _ in range(2):
            result = self.run_install("--prefix", str(prefix), SHELL="/bin/zsh")
            self.assertEqual(result.returncode, 0, result.stderr)
        profile = (self.root / "home/.zprofile").read_text()
        self.assertEqual(profile.count(f'export PATH="{prefix}/bin:$PATH"'), 1)

    def test_a_profile_path_line_says_how_new_terminals_get_it(self):
        result = self.run_install(SHELL="/bin/bash", SYSTEM_SKIP_LANDLOCK_CHECK="1")
        self.assertEqual(result.returncode, 0, result.stderr)
        profile = self.root / "home/.profile"
        self.assertIn(f"in {profile}; new terminals get it after you sign in again. "
                      f"Until then, run `. {profile}` in the terminal you are using", result.stdout)
        self.assertNotIn("open a new terminal", result.stdout)

    def fake_landlock(self, abi):
        self.command("python3", "#!/bin/sh\nprintf '%s\\n' \"" + str(abi) + "\"\n")

    def test_a_wsl1_kernel_is_told_what_it_is_not_another_distribution(self):
        self.fake_landlock(0)
        result = self.run_install(SYSTEM_SKIP_INSTALL="", SYSTEM_SKIP_DOCKER_CHECK="1",
                                  SUPABUILD_TEST_UNAME_R="4.4.0-26100-Microsoft")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("this Linux kernel (4.4.0-26100-Microsoft) does not offer Landlock version 3", result.stderr)
        self.assertIn("install: this is WSL1, which runs a 4.4 kernel that cannot be upgraded, so a newer distribution does not help.", result.stderr)
        self.assertEqual(result.stderr.count("4.4.0-26100-Microsoft"), 1, result.stderr)
        self.assertIn("use a Linux machine with Linux 6.2 or later with Landlock enabled", result.stderr)
        self.assertNotIn("WSL2", result.stderr)
        self.assertNotIn("lsm=", result.stderr)
        self.assertFalse(self.log.exists())

    def test_a_capital_stamped_kernel_that_is_not_wsl1_gets_the_distribution_advice(self):
        self.fake_landlock(0)
        result = self.run_install(SYSTEM_SKIP_INSTALL="", SYSTEM_SKIP_DOCKER_CHECK="1",
                                  SUPABUILD_TEST_UNAME_R="6.6.30-1-Microsoft")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("use Linux 6.2 or later with Landlock enabled. Ubuntu 24.04 and Debian 13 are supported.", result.stderr)
        self.assertIn("lsm=", result.stderr)
        self.assertNotIn("WSL1", result.stderr)

    def test_an_old_linux_kernel_still_gets_the_distribution_advice(self):
        self.fake_landlock(0)
        result = self.run_install(SYSTEM_SKIP_INSTALL="", SYSTEM_SKIP_DOCKER_CHECK="1",
                                  SUPABUILD_TEST_UNAME_R="5.15.0-91-generic")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("use Linux 6.2 or later with Landlock enabled. Ubuntu 24.04 and Debian 13 are supported.", result.stderr)
        self.assertIn("lsm=", result.stderr)
        self.assertNotIn("WSL1", result.stderr)

    def fake_docker(self, info_ok):
        self.command("docker", "#!/bin/sh\n" + ("exit 0\n" if info_ok else "exit 1\n"))

    def test_running_docker_starts_the_full_install_with_the_track(self):
        self.fake_docker(True)
        result = self.run_install("--track", "early-release", SYSTEM_SKIP_INSTALL="")
        self.assertIn("[2/3] Checking that Docker is running…", result.stdout)
        self.assertIn("Docker is running.", result.stdout)
        self.assertIn("[3/3] Installing System", result.stdout)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((self.root / "home/.local/bin/system.args").read_text(), "install --track early-release\n")

    def test_an_older_cli_installs_only_the_cli(self):
        self.fake_docker(True)
        result = self.run_install(SYSTEM_SKIP_INSTALL="", FAKE_SYSTEM_VERSION="0.1.11")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("installs the system CLI only", result.stdout)
        self.assertFalse((self.root / "home/.local/bin/system.args").exists())

    def test_an_installed_cli_that_does_not_run_fails_the_install(self):
        result = self.run_install(SYSTEM_SKIP_INSTALL="", SYSTEM_SKIP_LANDLOCK_CHECK="1",
                                  FAKE_SYSTEM_FAILS="version `GLIBC_2.39' not found")
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("version `GLIBC_2.39' not found", result.stderr)
        self.assertIn("does not run on this machine (exit status 1). Ubuntu 24.04 and Debian 13 are supported.",
                      result.stderr)
        self.assertNotIn("installs the system CLI only", result.stdout)

    def test_docker_check_can_be_skipped(self):
        result = self.run_install(SYSTEM_SKIP_INSTALL="", SYSTEM_SKIP_DOCKER_CHECK="1")
        self.assertIn("[2/3] Skipping the Docker check.", result.stdout)
        self.assertEqual((self.root / "home/.local/bin/system.args").read_text(), "install\n")

    def test_installed_but_stopped_docker_app_is_started_and_awaited(self):
        apps = self.root / "apps"
        (apps / "OrbStack.app").mkdir(parents=True)
        flag = self.root / "started"
        self.command("open", f'#!/bin/sh\necho "$@" >> "{self.root}/open"\n: > "{flag}"\n')
        self.command("docker", f'#!/bin/sh\n[ -f "{flag}" ]\n')
        result = self.run_install(SYSTEM_SKIP_INSTALL="", SYSTEM_APPLICATIONS_DIR=str(apps),
                                  SYSTEM_DOCKER_POLL_SECONDS="1")
        self.assertIn("OrbStack is installed but not running", result.stdout)
        self.assertIn("Waiting for Docker…", result.stdout)
        self.assertIn("-a OrbStack", (self.root / "open").read_text())
        self.assertIn("[3/3] Installing System", result.stdout)

    def test_an_interrupt_while_waiting_for_docker_stops_the_installer(self):
        apps = self.root / "apps"
        (apps / "OrbStack.app").mkdir(parents=True)
        self.command("open", "#!/bin/sh\nkill -INT $PPID\n")
        self.command("docker", "#!/bin/sh\nexit 1\n")
        result = self.run_install(SYSTEM_SKIP_INSTALL="", SYSTEM_APPLICATIONS_DIR=str(apps),
                                  SYSTEM_DOCKER_POLL_SECONDS="1", SYSTEM_SKIP_LANDLOCK_CHECK="1")
        self.assertEqual(result.returncode, 130, result.stderr)
        self.assertNotIn("Waiting for Docker", result.stdout)
        self.assertEqual(list(self.root.glob("system-install.*")), [])

    def test_missing_docker_without_a_terminal_exits_with_one_instruction(self):
        # No docker, no app, and no controlling terminal (run_install starts a new session).
        result = self.run_install(SYSTEM_SKIP_INSTALL="", SYSTEM_APPLICATIONS_DIR=str(self.root / "none"),
                                  SYSTEM_DOCKER=str(self.root / "no-docker"))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Docker is required", result.stderr)
        self.assertNotIn("[3/3]", result.stdout)

    def test_envelope_uses_signed_public_artifact_location(self):
        value = json.loads(self.catalog.read_bytes())
        pin = value['tracks']['general-release']['components']['system-helper']['artifacts']['local-linux-x86_64']
        pin['uri'] = 'https://dl.tryhamster.dev/components/build/system.tar.gz'
        self.catalog.write_text(json.dumps({'schema_version': 1, 'key_id': 'system-releases-v1',
            'payload': base64.b64encode(json.dumps(value).encode()).decode(),
            'signature': base64.b64encode(b'fixture-signature').decode()}))
        result = self.run_install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(pin['uri'], self.log.read_text())
        self.assertNotIn('tracks.json.sig', self.log.read_text())

    def test_invalid_signature_and_incomplete_envelope_are_rejected(self):
        self.command('openssl', '#!/bin/sh\nexit 1\n')
        result = self.run_install()
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn('/releases/', self.log.read_text())
        self.catalog.write_text(json.dumps({'schema_version': 1, 'payload': 'incomplete'}))
        result = self.run_install()
        self.assertNotEqual(result.returncode, 0)

    def test_linux_arm64_never_substitutes_the_amd64_artifact(self):
        result = self.run_install(system="Linux", machine="aarch64")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("has no build for linux-arm64", result.stderr)
        self.assertIn("This track has builds for linux-amd64.", result.stderr)
        self.assertNotIn("/releases/", self.log.read_text())

    def test_a_terminal_under_rosetta_is_told_to_run_the_installer_natively(self):
        self.command("sysctl", "#!/bin/sh\necho 1\n")
        result = self.run_install(system="Darwin", machine="x86_64")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("this terminal runs under Rosetta on an Apple silicon Mac", result.stderr)
        self.assertIn("curl -fsSL https://tryhamster.dev/install.sh | arch -arm64 sh", result.stderr)
        self.assertIn("if you passed options, add -s -- and the same options after sh", result.stderr)
        self.assertNotIn("supported platforms are darwin-arm64 and linux-amd64", result.stderr)
        self.assertNotIn("linux-arm64", result.stderr)
        self.assertFalse(self.log.exists(), "the refusal must fetch nothing")

    def test_a_windows_shell_is_told_windows_is_not_supported(self):
        for system in ("MINGW64_NT-10.0-26100", "MSYS_NT-10.0-26100", "CYGWIN_NT-10.0-26100"):
            with self.subTest(system=system):
                result = self.run_install(system=system, machine="x86_64")
                self.assertEqual(result.returncode, 1)
                self.assertEqual(result.stderr, "install: Windows is not supported; supported platforms are "
                                                "darwin-arm64 and linux-amd64\n")
                self.assertFalse(self.log.exists(), "the refusal must fetch nothing")

    def test_an_unsupported_platform_is_told_the_two_platforms_that_have_builds(self):
        result = self.run_install(system="Darwin", machine="x86_64")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("unsupported platform Darwin/x86_64; supported platforms are darwin-arm64 and linux-amd64", result.stderr)
        self.assertNotIn("linux-arm64", result.stderr)
        self.assertFalse(self.log.exists(), "the refusal must fetch nothing")

    def test_a_mac_without_command_line_tools_is_told_before_python3_runs(self):
        self.command("xcode-select", "#!/bin/sh\nexit 2\n")
        self.command("git", "#!/bin/sh\nexit 0\n")
        self.mac_catalog(OSS + "v0.1.44-update-poll.1/system-native-local-darwin-arm64-system-helper-b390.tar.gz")
        with mock.patch.object(os, "defpath", "/usr/bin:/bin"):
            result = self.run_install(system="Darwin", machine="arm64")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("install: this Mac needs Apple's Command Line Tools", result.stderr)
        self.assertIn("run xcode-select --install", result.stderr)
        self.assertIn("sudo softwareupdate -i", result.stderr)
        self.assertFalse(self.log.exists())

    def test_a_mac_with_its_own_python3_is_told_when_git_needs_the_command_line_tools(self):
        self.command("xcode-select", "#!/bin/sh\nexit 2\n")
        self.command("python3", f"#!/bin/sh\nexec {sys.executable} \"$@\"\n")
        self.mac_catalog(OSS + "v0.1.44-update-poll.1/system-native-local-darwin-arm64-system-helper-b390.tar.gz")
        with mock.patch.object(os, "defpath", "/usr/bin:/bin"):
            result = self.run_install(system="Darwin", machine="arm64", SYSTEM_SKIP_INSTALL="", SYSTEM_SKIP_DOCKER_CHECK="1")
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("install: this Mac needs Apple's Command Line Tools", result.stderr)
            self.assertFalse(self.log.exists())
            # Installing only the CLI never runs git.
            result = self.run_install(system="Darwin", machine="arm64")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue((self.root / "home/.local/bin/system").is_file())

    def test_a_mac_with_its_own_git_and_python3_installs_without_command_line_tools(self):
        self.command("xcode-select", "#!/bin/sh\nexit 2\n")
        self.command("git", "#!/bin/sh\nexit 0\n")
        self.command("python3", f"#!/bin/sh\nexec {sys.executable} \"$@\"\n")
        self.mac_catalog(OSS + "v0.1.44-update-poll.1/system-native-local-darwin-arm64-system-helper-b390.tar.gz")
        with mock.patch.object(os, "defpath", "/usr/bin:/bin"):
            result = self.run_install(system="Darwin", machine="arm64", SYSTEM_SKIP_INSTALL="", SYSTEM_SKIP_DOCKER_CHECK="1")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((self.root / "home/.local/bin/system.args").read_text(), "install\n")

    def mac_catalog(self, uri):
        value = json.loads(self.catalog.read_bytes())
        value["tracks"]["general-release"]["release_id"] = "system-0df8d4a747cfbd8127617d12"
        value["tracks"]["general-release"]["components"]["system-helper"]["artifacts"] = {
            "local-darwin-arm64": artifact(uri, self.archive.read_bytes())}
        self.catalog.write_text(json.dumps(value))

    def test_a_mac_github_release_asset_is_read_at_its_tag_on_the_public_origin(self):
        for repository in (OSS, RETIRED):
            with self.subTest(repository=repository):
                self.log.write_text("")
                self.mac_catalog(repository + "v0.1.44-update-poll.1/system-native-local-darwin-arm64-system-helper-b390.tar.gz")
                result = self.run_install(system="Darwin", machine="arm64")
                self.assertEqual(result.returncode, 0, result.stderr)
                requests = self.log.read_text().split()
                self.assertIn("https://dl.tryhamster.dev/releases/v0.1.44-update-poll.1/"
                              "system-native-local-darwin-arm64-system-helper-b390.tar.gz", requests)
                self.assertEqual([url for url in requests if "system-0df8d4a747cfbd8127617d12" in url], [])
                self.assertTrue((self.root / "home/.local/bin/system").is_file())

    def test_a_mac_artifact_at_any_other_address_stops_before_a_download(self):
        for uri in ("gs://private/system.tar.gz",
                    "https://github.com/someone-else/system/releases/download/v1/system.tar.gz",
                    "https://github.com/gethamster/oss-system/releases/download/v1/extra/system.tar.gz",
                    "https://github.com/gethamster/oss-system/releases/download/-v1/system.tar.gz",
                    "https://github.com/gethamster/oss-system/releases/download/" + "v" * 129 + "/system.tar.gz"):
            with self.subTest(uri=uri):
                self.log.write_text("")
                self.mac_catalog(uri)
                result = self.run_install(system="Darwin", machine="arm64")
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("install: artifact escaped the public release origin", result.stderr)
                self.assertNotIn("/releases/", self.log.read_text())


if __name__ == "__main__":
    unittest.main()
