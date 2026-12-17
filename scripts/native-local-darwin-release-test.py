#!/usr/bin/env python3
"""Developer-preview staging contract of the Mac release recipe."""
import copy
import importlib.util
from pathlib import Path
import unittest

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("mac_release", ROOT / "scripts/native-local-darwin-release.py")
release = importlib.util.module_from_spec(spec)
spec.loader.exec_module(release)

OSS = "https://github.com/gethamster/oss-system/releases/download/"
COMMIT, OLD = "a" * 40, "b" * 40


def pin(uri, digest="1"):
    return {"uri": uri, "sha256": digest * 64, "bytes": 10}


def tracks():
    entry = {
        "release_id": "system-old", "generation": 5, "feature_flags": {},
        "targets": {
            release.MAC_TARGET: {"components": ["openshell", "postgres", "system-helper"],
                                 "manifest": pin(OSS + "v1/system-update-local-darwin-arm64.json")},
            release.LINUX_TARGET: {"components": ["system-helper"],
                                   "manifest": pin("gs://${SYSTEM_ARTIFACT_BUCKET}/releases/v1-linux/m.json")},
            "standalone-linux-x86_64": {"components": ["openshell"], "manifest": pin("gs://x/releases/s/m.json")},
        },
        "components": {
            "system-helper": {"version": "0.1.1", "source_commit": OLD, "artifacts": {
                release.MAC_TARGET: pin(OSS + "v1/helper.tar.gz"),
                release.LINUX_TARGET: pin("gs://${SYSTEM_ARTIFACT_BUCKET}/releases/v1-linux/helper.tar.gz")}},
            "openshell": {"version": "0.1.6", "source_commit": OLD, "artifacts": {
                "standalone-linux-x86_64": pin("gs://${SYSTEM_ARTIFACT_BUCKET}/releases/s/openshell.tar.gz")}},
            "postgres": {"version": "17", "source_commit": OLD, "artifacts": {
                release.MAC_TARGET: pin(OSS + "v0/postgres.tar.gz")}},
        },
    }
    return {"schema_version": 1, "tracks": {name: copy.deepcopy({**entry, "generation": 5 + index})
                                            for index, name in enumerate(
                                                ("developer-preview", "early-release", "general-release"))}}


def artifact(uri, version, source=COMMIT, digest="2"):
    return {**pin(uri, digest), "kind": "application", "version": version, "source_commit": source}


def payloads():
    mac = {"catalog": pin(OSS + "v2/system-native-local-darwin-arm64.json"), "artifacts": {
        "system-helper": artifact(OSS + "v2/helper-new.tar.gz", "0.1.2"),
        "openshell": artifact(OSS + "v2/openshell.tar.gz", "0.1.6", OLD),
        "local-sandbox-access": artifact(OSS + "v2/access.tar.gz", COMMIT),
        "postgres": artifact(OSS + "v0/postgres.tar.gz", "17", OLD, "1"),
    }}
    linux = {"catalog": pin("gs://real-bucket/releases/v2-linux/system-native-local-linux-x86_64.json"), "artifacts": {
        "system-helper": artifact("gs://real-bucket/releases/v2-linux/helper.tar.gz", "0.1.2", digest="3")}}
    return mac, linux


class PortTests(unittest.TestCase):
    def test_a_catalog_with_two_services_on_one_port_is_refused(self):
        catalog = {"profile": {"services": {"sandbox-owner": {"ports": {"http": 17424}},
                                            "studio": {"ports": {"http": 17410}}}}}
        release.require_unique_ports(catalog)
        catalog["profile"]["services"]["dependency-preparation"] = {"ports": {"http": 17424}}
        with self.assertRaisesRegex(Exception, "duplicate listening port 17424: dependency-preparation and sandbox-owner"):
            release.require_unique_ports(catalog)


class ComponentRepositoryTests(unittest.TestCase):
    def test_a_component_from_another_repository_binds_that_repositorys_tree(self):
        import json, subprocess, tempfile
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            def repository(name):
                path = root / name
                path.mkdir()
                git = ["git", "-C", str(path), "-c", "user.name=t", "-c", "user.email=t@example.invalid"]
                subprocess.run(git + ["init", "-q"], check=True)
                (path / "README").write_text(name)
                subprocess.run(git + ["add", "."], check=True)
                subprocess.run(git + ["commit", "-q", "-m", name], check=True)
                commit = subprocess.check_output(git + ["rev-parse", "HEAD"], text=True).strip()
                tree = subprocess.check_output(git + ["rev-parse", "HEAD^{tree}"], text=True).strip()
                return path, commit, tree
            system, system_commit, _ = repository("system")
            releases, releases_commit, releases_tree = repository("releases")
            payload = root / "payloads" / "releases" / "bin"
            payload.mkdir(parents=True)
            (payload / "releases").write_bytes(b"\xcf\xfa\xed\xfe")
            work = root / "work"
            work.mkdir()
            (work / "release.json").write_text(json.dumps({
                "source_commit": system_commit, "release_tag": "tag", "system_version": "0.1.0",
                "payloads": str(root / "payloads"), "repository": str(system),
                "components": {"releases": {"version": releases_commit, "source_commit": releases_commit,
                                            "repository": str(releases)}}}))
            mac = release.Release(work)
            self.assertEqual(mac.repository_of("releases"), releases.resolve())
            release.receipts(mac)
            receipt = json.loads((work / "receipts" / "releases.json").read_text())
            self.assertEqual(receipt["inputs"], [{"sourceCommit": releases_commit, "sourceTree": releases_tree}])
            config = json.loads((work / "release.json").read_text())
            config["components"]["releases"]["repository"] = "relative"
            (work / "release.json").write_text(json.dumps(config))
            with self.assertRaisesRegex(Exception, "existing absolute checkout"):
                release.Release(work)


def harness(serves, speaks):
    """An interface declaration: the agent serves agent-harness SERVES and speaks studio-agent-api SPEAKS."""
    return {"schema_version": 1, "components": ["agent", "studio"], "interfaces": {
        "agent-harness": {"provider": "agent", "serves": {"min": serves[0], "max": serves[1]},
                          "consumers": {"studio": {"speaks": serves[1]}}},
        "studio-agent-api": {"provider": "studio", "serves": {"min": speaks, "max": speaks},
                             "consumers": {"agent": {"speaks": speaks}}}}}


class ChiefCompatibilityTests(unittest.TestCase):
    """Studio and the Mac sandbox agent publish separately and must still talk to each other."""

    def setUp(self):
        import json, subprocess, tempfile
        self.temporary = tempfile.TemporaryDirectory()
        self.root = Path(self.temporary.name)
        self.system = self.root / "system"
        self.system.mkdir()
        self.git = ["git", "-C", str(self.system), "-c", "user.name=t", "-c", "user.email=t@example.invalid"]
        subprocess.run(self.git + ["init", "-q"], check=True)
        (self.system / "README").write_text("before the declaration")
        self.undeclared = self.commit("README")
        self.old = self.declare(harness((1, 3), 1))
        self.new = self.declare(harness((4, 6), 30))
        self.json = json

    def tearDown(self):
        self.temporary.cleanup()

    def commit(self, *paths):
        import subprocess
        subprocess.run(self.git + ["add", *paths], check=True)
        subprocess.run(self.git + ["commit", "-q", "-m", "x"], check=True)
        return subprocess.check_output(self.git + ["rev-parse", "HEAD"], text=True).strip()

    def declare(self, value):
        import json
        (self.system / "contracts").mkdir(exist_ok=True)
        (self.system / "contracts/interfaces.json").write_text(json.dumps(value))
        return self.commit("contracts/interfaces.json")

    def release(self, components):
        work = self.root / ("work-" + str(len(list(self.root.iterdir()))))
        work.mkdir()
        (work / "release.json").write_text(self.json.dumps({
            "source_commit": self.new, "release_tag": "tag", "system_version": "0.1.0",
            "payloads": str(self.root / "payloads"), "repository": str(self.system),
            "components": {name: {"version": commit, "source_commit": commit} for name, commit in components.items()}}))
        return release.Release(work)

    def baseline(self, **commits):
        return {"artifacts": {name.replace("_", "-"): {"source_commit": commit} for name, commit in commits.items()}}

    def test_a_studio_past_the_stale_sandbox_agent_is_refused(self):
        # The published Mac release: Studio signs P-384 proofs (agent-harness 6), the
        # sandbox agent from before them serves 1 to 3 and Chief refuses every message.
        mac = self.release({"studio": self.new})
        with self.assertRaisesRegex(ValueError, "agent-harness level 6, sandbox-agent .* serves 1 to 3") as refused:
            release.require_compatible_chief(mac, self.baseline(studio=self.old, sandbox_agent=self.old))
        self.assertIn("studio-agent-api level 1, studio", str(refused.exception))

    def test_a_sandbox_agent_older_than_the_published_studio_is_refused(self):
        mac = self.release({"sandbox-agent": self.old})
        with self.assertRaisesRegex(ValueError, "cannot talk to each other"):
            release.require_compatible_chief(mac, self.baseline(studio=self.new, sandbox_agent=self.new))

    def test_a_sandbox_agent_that_serves_the_studio_is_assembled(self):
        mac = self.release({"sandbox-agent": self.new})
        release.require_compatible_chief(mac, self.baseline(studio=self.new, sandbox_agent=self.old))
        release.require_compatible_chief(self.release({"system-helper": self.new}),
                                         self.baseline(studio=self.old, sandbox_agent=self.old))

    def test_commits_before_the_declaration_count_as_level_one(self):
        before = {"studio": (self.undeclared, None), "sandbox-agent": (self.old, release.interfaces_at(self.system, self.old))}
        self.assertEqual(release.interface_mismatches(before), [])
        before["sandbox-agent"] = (self.new, release.interfaces_at(self.system, self.new))
        self.assertEqual(len(release.interface_mismatches(before)), 2)

    def test_a_catalog_without_the_sandbox_agent_has_nothing_to_pair(self):
        release.require_compatible_chief(self.release({"studio": self.new}), self.baseline(studio=self.old))

    def test_a_commit_the_checkout_lacks_is_refused(self):
        mac = self.release({"studio": self.new})
        with self.assertRaisesRegex(ValueError, "lacks commit"):
            release.require_compatible_chief(mac, self.baseline(studio=self.new, sandbox_agent="c" * 40))


class StagePreviewTests(unittest.TestCase):
    def staged(self):
        mac, linux = payloads()
        before = tracks()
        mac_pin = release.manifest_pin(mac, release.MAC_PREFIX + ".json", b"mac")
        linux_pin = release.manifest_pin(linux, release.LINUX_PREFIX + ".json", b"linux")
        return before, release.stage_preview(before, mac, mac_pin, linux, linux_pin, digest=lambda value: "f" * 64)

    def test_only_developer_preview_selects_the_new_targets(self):
        before, after = self.staged()
        for track in ("early-release", "general-release"):
            self.assertEqual(after["tracks"][track], before["tracks"][track])
        preview = after["tracks"]["developer-preview"]
        self.assertEqual(preview["generation"], 8)
        self.assertEqual(preview["release_id"], "system-" + "f" * 24)
        self.assertEqual(preview["targets"][release.MAC_TARGET]["manifest"]["uri"],
                         OSS + "v2/system-update-local-darwin-arm64.json")
        self.assertEqual(preview["targets"][release.MAC_TARGET]["components"],
                         ["local-sandbox-access", "openshell", "postgres", "system-helper"])
        self.assertEqual(preview["targets"][release.LINUX_TARGET]["manifest"]["uri"],
                         "gs://${SYSTEM_ARTIFACT_BUCKET}/releases/v2-linux/system-update-local-linux-x86_64.json")

    def test_changed_components_get_new_pins_and_unchanged_ones_keep_theirs(self):
        before, after = self.staged()
        components = after["tracks"]["developer-preview"]["components"]
        self.assertEqual(components["system-helper"], {"version": "0.1.2", "source_commit": COMMIT, "artifacts": {
            release.MAC_TARGET: pin(OSS + "v2/helper-new.tar.gz", "2"),
            release.LINUX_TARGET: pin("gs://${SYSTEM_ARTIFACT_BUCKET}/releases/v2-linux/helper.tar.gz", "3")}})
        # Same version: only the Mac artifact is added beside the standalone pin.
        self.assertEqual(set(components["openshell"]["artifacts"]), {"standalone-linux-x86_64", release.MAC_TARGET})
        self.assertEqual(components["openshell"]["version"], "0.1.6")
        self.assertEqual(components["local-sandbox-access"]["artifacts"],
                         {release.MAC_TARGET: pin(OSS + "v2/access.tar.gz", "2")})
        self.assertEqual(components["postgres"], before["tracks"]["developer-preview"]["components"]["postgres"])

    def test_a_new_version_cannot_strand_another_targets_pin(self):
        mac, linux = payloads()
        mac["artifacts"]["openshell"]["version"] = "0.1.7"
        with self.assertRaisesRegex(ValueError, "other targets still pin the old one"):
            release.stage_preview(tracks(), mac, release.manifest_pin(mac, "m.json", b"m"))


class StagePlanTests(unittest.TestCase):
    def test_mac_assets_are_published_with_the_immutable_release(self):
        files = [Path("/w/system-update-local-darwin-arm64.json"), Path("/w/catalog.json"), Path("/w/a.tar.gz")]
        linux = [Path("/w/linux.json")]
        plan = release.stage_plan("v9", COMMIT, [("mac", OSS + "v9/", files),
                                                 ("linux", "gs://bucket/releases/v9-linux/", linux)], "project")
        self.assertEqual(len(plan), 2)
        self.assertEqual(plan[0][:4], ["gh", "release", "create", "v9"])
        self.assertEqual(plan[0][-3:], files)
        self.assertFalse(any(command[:3] == ["gh", "release", "upload"] for command in plan))
        self.assertEqual(plan[1], ["gcloud", "storage", "cp", "--no-clobber", *linux,
                                   "gs://bucket/releases/v9-linux/", "--project=project"])

    def test_assets_must_belong_to_the_release(self):
        with self.assertRaisesRegex(ValueError, "this release tag"):
            release.stage_plan("v9", COMMIT, [("mac", OSS + "v8/", [])], "project")
        with self.assertRaisesRegex(ValueError, "private prefix"):
            release.stage_plan("v9", COMMIT, [("linux", "gs://bucket/releases/v8-linux/", [])], "project")


if __name__ == "__main__":
    unittest.main()
