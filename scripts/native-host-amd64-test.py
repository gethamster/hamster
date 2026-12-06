#!/usr/bin/env python3
"""Producer integrity contracts; synthetic ELF headers never execute."""
import importlib.util
import json
from pathlib import Path
import struct
import tarfile
import tempfile
import unittest

spec = importlib.util.spec_from_file_location("native_host_amd64", Path(__file__).with_name("native-host-amd64.py"))
producer = importlib.util.module_from_spec(spec)
spec.loader.exec_module(producer)
PIN = "a" * 40


def elf(machine=62):
    return b"\x7fELF\x02\x01" + b"\0" * 12 + struct.pack("<H", machine) + b"synthetic"


class ProducerTests(unittest.TestCase):
    def reference(self):
        return {"completeSystem": True, "profile": {"artifacts": {
            "agent": {"sourceCommit": "b" * 40}, "signals": {"sourceCommit": "c" * 40},
            "walgit": {"sourceCommit": "d" * 40}, "horde": {"sourceCommit": "a" * 40}}}}

    def test_explicit_python_launcher_does_not_require_executable_mode(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            (root / "identity/bin").mkdir(parents=True)
            script = root / "identity/bin/run.py"
            script.write_text("print('identity launcher')\n")
            script.chmod(0o644)
            service = {"artifact":"identity", "executable":"bin/run.py", "interpreter":"python3"}
            producer.verify_service_payloads({"profile":{"services":{"identity":service}}}, root)
            self.assertEqual(script.stat().st_mode & 0o777, 0o644)

    def test_python_launcher_exemption_is_narrow(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            (root / "identity/bin").mkdir(parents=True)
            script = root / "identity/bin/run.py"
            script.write_text("print('identity launcher')\n")
            script.chmod(0o644)
            for extra in ({}, {"interpreter":"python2"}, {"interpreter":"python3", "runtimeExecutable":"bin/run.py"}):
                with self.subTest(extra=extra), self.assertRaises(ValueError):
                    service = {"artifact":"identity", "executable":"bin/run.py", **extra}
                    producer.verify_service_payloads({"profile":{"services":{"identity":service}}}, root)

    def test_plan_keeps_published_owner_pins_and_only_explicit_overrides(self):
        catalog = self.reference()
        before = json.dumps(catalog, sort_keys=True)
        plan = producer.build_plan(catalog, PIN, {"signals": "e" * 40})
        self.assertEqual(plan["components"]["agent"]["sourceCommit"], PIN)
        self.assertEqual(plan["components"]["signals"]["sourceCommit"], "e" * 40)
        self.assertEqual(plan["components"]["walgit"]["sourceCommit"], "d" * 40)
        self.assertNotIn("horde", plan["components"])
        self.assertEqual(before, json.dumps(catalog, sort_keys=True))

    def test_plan_preserves_exact_local_agent_model_configuration(self):
        catalog = self.reference()
        execution = {'profile':'local','sandboxBackend':'process','modelProvider':'openai',
                     'modelId':'qualified-model','contextWindowTokens':65536}
        catalog['applications'] = {'manifest':{'applications':{'agent':{'local':{'execution':execution}}}}}
        plan = producer.build_plan(catalog, PIN)
        self.assertEqual(plan['components']['agent']['execution'], execution)
        plan['components']['agent']['execution']['modelId'] = 'changed'
        self.assertEqual(execution['modelId'], 'qualified-model')
        execution['sandboxBackend'] = 'openshell'
        with self.assertRaisesRegex(ValueError, 'local process'):
            producer.build_plan(catalog, PIN)

    def test_unsafe_artifact_names_never_escape_component_root(self):
        catalog = self.reference()
        catalog["profile"]["artifacts"]["../escape"] = {"sourceCommit": PIN}
        with self.assertRaises(ValueError):
            producer.build_plan(catalog, PIN)

    def test_unmeasured_acquisition_receipts_cannot_attest_payload(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp) / "payload"
            root.mkdir()
            (root / "bin").write_bytes(elf())
            plan = {"components": {"signals": {"sourceCommit": PIN}}}
            with self.assertRaises(ValueError):
                producer.record_payload(plan, "signals", root, Path(temp) / "receipt.json",
                                        [{"sha256": "f" * 64, "bytes": 1}])

    def test_every_elf_is_checked_and_symlinks_are_rejected(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            (root / "main").write_bytes(elf())
            self.assertEqual(producer.platform_files(root), ["main"])
            (root / "foreign").write_bytes(elf(183))
            with self.assertRaisesRegex(ValueError, "not Linux AMD64"):
                producer.platform_files(root)
            (root / "foreign").unlink()
            (root / "alias").symlink_to(root / "main")
            with self.assertRaisesRegex(ValueError, "link or special"):
                producer.platform_files(root)

    def test_archive_bytes_are_reproducible_and_have_no_links(self):
        with tempfile.TemporaryDirectory() as temp:
            base = Path(temp)
            root = base / "payload"
            (root / "bin").mkdir(parents=True)
            (root / "bin/main").write_bytes(elf())
            (root / "bin/main").chmod(0o755)
            producer.archive_payload(root, base / "one.tar.gz")
            producer.archive_payload(root, base / "two.tar.gz")
            self.assertEqual(producer.sha(base / "one.tar.gz"), producer.sha(base / "two.tar.gz"))
            with tarfile.open(base / "one.tar.gz") as archive:
                self.assertEqual([(m.name, m.mode, m.mtime) for m in archive], [("bin/main", 0o755, 0)])

    def test_missing_catalog_components_are_rejected_before_output(self):
        with tempfile.TemporaryDirectory() as temp:
            output = Path(temp) / "release"
            plan = {"schemaVersion": 1, "platform": producer.PLATFORM, "components": {}}
            with self.assertRaisesRegex(ValueError, "complete catalog"):
                producer.assemble(self.reference(), plan, Path(temp), output)
            self.assertFalse(output.exists())

    def test_failed_assembly_never_exposes_a_partial_release_directory(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            catalog = self.reference()
            plan = producer.build_plan(catalog,PIN)
            with self.assertRaises(OSError):
                producer.assemble(catalog,plan,root / "missing-components",root / "release")
            self.assertFalse((root / "release").exists())

    def test_native_dependency_commands_point_at_their_actual_amd64_elfs(self):
        catalog={"profile":{"services":{
            "mongodb":{"executable":"bin/mongod","runtimeExecutable":"lib/ld-linux-aarch64.so.1"},
            "rustfs":{"executable":"bin/rustfs","runtimeExecutable":"lib/ld-linux-aarch64.so.1","arguments":["server","data"]},
            "postgres":{"executable":"bin/postgres","runtimeExecutable":"usr/lib/postgresql/17/bin/postgres"},
            "walgit":{"executable":"bin/walgit-server","runtimeExecutable":"lib/ld-linux-aarch64.so.1"}}}}
        producer.native_runtime_paths(catalog)
        self.assertEqual(catalog["profile"]["services"]["mongodb"]["runtimeExecutable"],"bin/mongod")
        self.assertEqual(catalog["profile"]["services"]["rustfs"]["runtimeExecutable"],"bin/rustfs")
        self.assertEqual(catalog["profile"]["services"]["rustfs"]["arguments"],["server","data"])
        self.assertEqual(catalog["profile"]["services"]["postgres"]["runtimeExecutable"],"bin/postgres")
        self.assertEqual(catalog["profile"]["services"]["walgit"]["runtimeExecutable"],"libexec/system-native/walgit-server")

    def test_clickstack_consumes_the_independently_selected_node_artifact(self):
        catalog={"profile":{"services":{"web":{"artifact":"clickstack","executable":"bin/node",
            "arguments":["{artifact}/web/packages/app/server.js"],"environment":{"APP":"{artifact}/app"}}}}}
        producer.node_runtime(catalog)
        service=catalog["profile"]["services"]["web"]
        self.assertEqual(service["artifact"],"node")
        self.assertEqual(service["executable"],"bin/node")
        self.assertEqual(service["arguments"],["{artifact:clickstack}/web/packages/app/server.js"])
        self.assertEqual(service["environment"]["APP"],"{artifact:clickstack}/app")

    def test_native_distribution_manifest_has_only_measured_native_assets(self):
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary)
            (root / producer.CATALOG).write_text("catalog")
            (root / "helper.tar.gz").write_bytes(b"verified helper")
            (root / "provenance.json").write_text("{}")
            catalog={"profile":{"artifacts":{"system-helper":{"archive":"helper.tar.gz","sourceCommit":PIN}}},
                     "applications":{"manifest":{"applications":{"agent":{"local":{"sourceCommit":PIN}},
                     "studio":{"sourceCommit":PIN}}}}}
            evidence={"system-helper":{"inputs":[{"sourceCommit":PIN,"sourceTree":"b"*40}]}}
            manifest=producer.distribution_manifest({"systemCommit":PIN},catalog,evidence,root,"0.1.12-native.1")
            self.assertEqual(manifest["nativeCatalogs"]["local/linux-x86_64"]["asset"],producer.CATALOG)
            self.assertEqual(manifest["cliPlatforms"][producer.TARGET]["asset"],"helper.tar.gz")
            self.assertEqual(manifest["sourceTree"],"b"*40)
            self.assertEqual(manifest["version"],"0.1.12-native.1")
            self.assertNotIn("images",manifest)
            self.assertNotIn("bootstrapSources",manifest)
            self.assertEqual(manifest["assets"]["helper.tar.gz"]["sha256"],producer.sha(root / "helper.tar.gz"))

    def test_complete_release_assembly_binds_native_apps_cli_archives_and_provenance(self):
        from unittest.mock import patch
        with tempfile.TemporaryDirectory() as temporary:
            base=Path(temporary)
            components=base / "components"
            package="system-agent-0.1.0-"+producer.TARGET
            names=["agent","studio","system-helper","walgit"]
            catalog={"completeSystem":True,"schemaVersion":1,"profile":{"artifacts":{name:{"sourceCommit":PIN} for name in names},
                "services":{"agent":{"artifact":"agent","executable":package+"/bin/native_package.py","runtimeExecutable":package+"/bin/system-agent","arguments":[],"environment":{}},
                    "studio":{"artifact":"studio","executable":"studio/bin/studio","arguments":[],"environment":{}},
                    "walgit":{"artifact":"walgit","executable":"bin/walgit-server","arguments":[],"environment":{}}}},
                "applications":{"agentPath":package,"studioPath":"studio","manifest":{"images":{"legacy":"not-native"},"applications":{"agent":{},"studio":{}}}}}
            plan=producer.build_plan(catalog,PIN)
            source=base / "source.tar"
            source.write_bytes(b"synthetic source acquisition")
            for name,paths in {"agent":[package+"/bin/system-agent"],"studio":["studio/bin/studio"],
                "system-helper":["bin/system"],
                "walgit":["libexec/system-native/walgit-server"]}.items():
                for namepath in paths:
                    destination=components / name / namepath
                    destination.parent.mkdir(parents=True,exist_ok=True)
                    destination.write_bytes(elf())
                    destination.chmod(0o755)
            for name,path in [("agent",package+"/bin/native_package.py"),("walgit","bin/walgit-server")]:
                destination=components / name / path
                destination.parent.mkdir(parents=True,exist_ok=True)
                destination.write_text("#!/bin/sh\nexit 0\n")
                destination.chmod(0o755)
            (components / "agent" / package / "manifest.json").write_text(json.dumps({
                "platform":{"rustTarget":producer.TARGET},"source":{"gitCommit":PIN,"dirty":False},
                "build":{"execution":{"profile":"local","sandboxBackend":"process"}},"artifacts":{},
                "application":{"revision":"source:synthetic"},"adamSdk":{"gitRevision":"c"*40}}))
            for name in names:
                producer.record_payload(plan,name,components / name,components / (name+".provenance.json"),[{
                    "path":str(source),"sha256":producer.sha(source),"bytes":source.stat().st_size,"sourceCommit":PIN,"sourceTree":"b"*40}])
            with patch.object(producer.subprocess,"run"):
                producer.assemble(catalog,plan,components,base / "release","0.1.12-native.1")
            manifest=producer.load(base / "release/distribution-manifest.json")
            assembled=producer.load(base / "release" / producer.CATALOG)
            self.assertEqual(set(assembled["profile"]["artifacts"]),set(names))
            self.assertEqual(assembled["applications"]["manifest"]["compositionProfile"],"native")
            self.assertNotIn("images",assembled["applications"]["manifest"])
            self.assertEqual(assembled["applications"]["manifest"]["sourceTree"],"b"*40)
            self.assertEqual(assembled["applications"]["manifest"]["sourceCommit"],PIN)
            self.assertEqual(assembled["applications"]["manifest"]["version"],"0.1.12-native.1")
            self.assertEqual(manifest["sourceCommit"],PIN)
            self.assertEqual((base / "release/bin/system").read_bytes(),elf())
            for name,row in manifest["assets"].items():
                self.assertEqual(producer.sha(base / "release" / name),row["sha256"])


class SpliceTests(unittest.TestCase):
    PACKAGE = "system-agent-0.1.0-" + producer.TARGET

    def baseline(self):
        pin = lambda name, digest: {"archive": "system-native-local-linux-x86_64-" + name + "-old.tar.gz",
                                    "sha256": digest * 64, "bytes": 5, "sourceCommit": "b" * 40,
                                    "platform": producer.PLATFORM}
        artifacts = {"agent": pin("agent", "1"), "studio": pin("studio", "2"), "walgit": pin("walgit", "3")}
        return {"completeSystem": True, "schemaVersion": 1, "profile": {"artifacts": artifacts, "services": {
            "agent": {"artifact": "agent", "executable": self.PACKAGE + "/bin/native_package.py",
                      "runtimeExecutable": self.PACKAGE + "/bin/system-agent", "arguments": [], "environment": {}},
            "studio": {"artifact": "studio", "executable": "studio/bin/studio", "arguments": [], "environment": {}},
            "walgit": {"artifact": "walgit", "executable": "bin/walgit-server", "arguments": [], "environment": {}}}},
            "applications": {"agentPath": self.PACKAGE, "studioPath": "studio", "manifest": {
                "version": "0.1.41", "sourceCommit": "b" * 40, "applications": {
                    "agent": {"local": {"asset": artifacts["agent"]["archive"]}},
                    "studio": {"asset": artifacts["studio"]["archive"]}},
                "assets": {row["archive"]: {"sha256": row["sha256"], "bytes": 5} for row in artifacts.values()}}}}

    def payload(self, base, name):
        root = base / name
        if name == "studio":
            (root / "studio/bin").mkdir(parents=True)
            (root / "studio/bin/studio").write_bytes(elf())
            (root / "studio/bin/studio").chmod(0o755)
        else:
            package = root / self.PACKAGE
            (package / "bin").mkdir(parents=True)
            (package / "bin/system-agent").write_bytes(elf())
            (package / "bin/native_package.py").write_text("#!/bin/sh\nexit 0\n")
            for path in (package / "bin").iterdir():
                path.chmod(0o755)
            (package / "manifest.json").write_text(json.dumps({
                "platform": {"rustTarget": producer.TARGET}, "source": {"gitCommit": PIN, "dirty": False},
                "build": {"execution": {"profile": "local", "sandboxBackend": "process"}},
                "artifacts": {"binarySha256": "9" * 64}, "application": {"revision": "source:new"},
                "adamSdk": {"gitRevision": "c" * 40}}))
        receipt = {"schemaVersion": 1, "artifact": name, "platform": producer.PLATFORM, "sourceCommit": PIN,
                   "files": producer.inventory(root)}
        return root, receipt

    def test_studio_splice_replaces_only_studio_and_its_application_row(self):
        with tempfile.TemporaryDirectory() as temporary:
            base, before = Path(temporary), self.baseline()
            root, receipt = self.payload(base, "studio")
            catalog = producer.load(producer.splice(before, "studio", root, receipt, base / "out"))
            studio = catalog["profile"]["artifacts"]["studio"]
            self.assertEqual(producer.sha(base / "out" / studio["archive"]), studio["sha256"])
            self.assertEqual(studio["sourceCommit"], PIN)
            for name in ("agent", "walgit"):
                self.assertEqual(catalog["profile"]["artifacts"][name], before["profile"]["artifacts"][name])
            self.assertEqual(catalog["profile"]["services"], before["profile"]["services"])
            row = catalog["applications"]["manifest"]["applications"]["studio"]
            self.assertEqual(row, {"asset": studio["archive"], "sourceCommit": PIN,
                                   "binarySha256": producer.sha(root / "studio/bin/studio")})
            self.assertEqual(catalog["applications"]["manifest"]["applications"]["agent"],
                             before["applications"]["manifest"]["applications"]["agent"])
            self.assertEqual(set(catalog["applications"]["manifest"]["assets"]),
                             {row["archive"] for row in catalog["profile"]["artifacts"].values()})
            self.assertEqual(before, self.baseline())

    def test_helper_splice_refreshes_retained_sandbox_hooks_without_changing_services(self):
        with tempfile.TemporaryDirectory() as temporary:
            base, before = Path(temporary), self.baseline()
            before["profile"]["artifacts"]["system-helper"] = {
                "archive": "old-helper.tar.gz", "sha256": "8" * 64, "bytes": 5,
                "sourceCommit": "b" * 40, "platform": producer.PLATFORM}
            services = before["profile"]["services"]
            for name in ["openshell-gateway", "sandbox-access", "sandbox-owner"]:
                services[name] = {"artifact": "agent", "environment": {}, "ports": {"http": 17422}}
            legacy = {"artifact": "system-helper", "service": "openshell-gateway",
                      "arguments": ["sandbox", "prepare"], "unlessExists": "config/sandbox/prepared.json"}
            unrelated = {"artifact": "walgit", "service": "walgit", "arguments": ["preserve"]}
            before["initialise"] = [legacy, unrelated]
            original = json.dumps(before, sort_keys=True)
            root = base / "system-helper"
            (root / "bin").mkdir(parents=True)
            (root / "bin/system").write_bytes(elf())
            receipt = {"artifact": "system-helper", "platform": producer.PLATFORM,
                       "sourceCommit": PIN, "files": producer.inventory(root)}
            result = producer.load(producer.splice(before, "system-helper", root, receipt, base / "out"))
            self.assertEqual(result["profile"]["services"], services)
            self.assertIn(unrelated, result["initialise"])
            prepare = next(item for item in result["initialise"] if item["service"] == "openshell-gateway")
            self.assertEqual(prepare["unlessExists"], "config/sandbox/refresh-on-start")
            self.assertIn("--access", prepare["arguments"])
            self.assertEqual(sum(item.get("arguments", [])[:2] == ["sandbox", "migrate-keys"]
                                 for item in result["initialise"]), 1)
            self.assertEqual(json.dumps(before, sort_keys=True), original)

    def test_splice_reuses_a_matching_archive_and_rejects_a_stale_one(self):
        with tempfile.TemporaryDirectory() as temporary:
            base = Path(temporary)
            root, receipt = self.payload(base, "studio")
            made = base / "made.tar.gz"
            producer.archive_payload(root, made)
            fresh = producer.load(producer.splice(self.baseline(), "studio", root, receipt, base / "fresh"))
            reused = producer.load(producer.splice(self.baseline(), "studio", root, receipt, base / "reused", made))
            self.assertEqual(fresh, reused)
            (root / "studio/bin/studio").write_bytes(elf() + b"changed")
            receipt = {**receipt, "files": producer.inventory(root)}
            with self.assertRaisesRegex(ValueError, "Archive differs"):
                producer.splice(self.baseline(), "studio", root, receipt, base / "stale", made)

    def test_agent_splice_rebinds_the_local_agent_identity(self):
        from unittest.mock import patch
        with tempfile.TemporaryDirectory() as temporary:
            base = Path(temporary)
            root, receipt = self.payload(base, "agent")
            with patch.object(producer.subprocess, "run"):
                catalog = producer.load(producer.splice(self.baseline(), "agent", root, receipt, base / "out"))
            agent = catalog["applications"]["manifest"]["applications"]["agent"]["local"]
            self.assertEqual(agent["asset"], catalog["profile"]["artifacts"]["agent"]["archive"])
            self.assertEqual((agent["sourceCommit"], agent["sourceRevision"]), (PIN, "source:new"))
            self.assertEqual(agent["execution"], {"profile": "local", "sandboxBackend": "process"})

    def test_splice_rejects_changed_payloads_foreign_components_and_overwrite(self):
        with tempfile.TemporaryDirectory() as temporary:
            base = Path(temporary)
            root, receipt = self.payload(base, "studio")
            with self.assertRaisesRegex(ValueError, "Baseline catalog lacks"):
                producer.splice(self.baseline(), "unknown-service", root, {**receipt, "artifact": "unknown-service"}, base / "a")
            (root / "studio/extra").write_text("late")
            with self.assertRaisesRegex(ValueError, "changed after production"):
                producer.splice(self.baseline(), "studio", root, receipt, base / "b")
            (root / "studio/extra").unlink()
            (base / "c").mkdir()
            with self.assertRaisesRegex(ValueError, "already exists"):
                producer.splice(self.baseline(), "studio", root, receipt, base / "c")
            (root / "studio/bin/helper").write_bytes(elf())
            (root / "studio/bin/studio").unlink()
            with self.assertRaisesRegex(ValueError, "Missing service executable"):
                producer.splice(self.baseline(), "studio", root, {**receipt, "files": producer.inventory(root)},
                                base / "d")


if __name__ == "__main__":
    unittest.main()
