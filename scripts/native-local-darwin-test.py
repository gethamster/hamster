#!/usr/bin/env python3
"""Packaging fixtures are integrity checks, never Mac runtime qualification."""
import copy
import hashlib
import importlib.util
import io
import struct
import json
from pathlib import Path
import subprocess
import tarfile
import tempfile
import unittest
from unittest.mock import patch


def module(name, filename):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(filename))
    value = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(value)
    return value


recipe = module("mac_recipe", "native-local-darwin.py")
sandbox_recipe = module("mac_sandbox_recipe", "native-local-darwin-sandbox.py")
portable = module("portable_fixtures", "portable-native-release-test.py")
MACHO = b"\xcf\xfa\xed\xfe\x0c\x00\x00\x01" + b"\x00" * 24
# Retained v0.1.14-tracks.1 catalog's measured delivery-image inventory.
HISTORICAL_DELIVERY_HASHES = {
    "/usr/local/bin/horde": "782af972b3283dae8eb7e33571f54564bd5b3ab9aa9a54fe300c4ba30f7cb264",
    "/usr/local/bin/horde-bridge": "017c9c5cf5273c8f41643e53095a6edef1cddd97919ce6c8765320a8a9789b9b",
    "/usr/local/bin/system-admission": "01aac97c93124adfe65557d4a53384e62be3c4f2673b10d234965bcd5b69e7ee",
    "/usr/local/bin/system-delivery": "8d14664b44ccb8ebd9e037dbfc98e660050477b82bbedd4d872ba6d610fdc702",
    "/usr/local/bin/system-worker": "70b12a97ef4c3d7078468803f9092b8379d9e2258791150eafcc1aaee5c59cc6",
}


def macho(*links):
    """A synthetic ARM64 Mach-O whose load commands name these (command, path) links."""
    commands = b""
    for command, path in links:
        name = path.encode() + b"\0"
        name += b"\0" * (-(len(name) + 24) % 8)
        commands += struct.pack("<IIIIII", command, 24 + len(name), 24, 2, 0, 0) + name
    count = len(links)
    return b"\xcf\xfa\xed\xfe\x0c\x00\x00\x01" + struct.pack("<IIIII", 0, 2, count, len(commands), 0) \
        + b"\0" * 4 + commands


def bundle(path, name="bin/service", payload=MACHO):
    with tarfile.open(path, "w:gz") as archive:
        header = tarfile.TarInfo(name)
        header.size, header.mode = len(payload), 0o755
        archive.addfile(header, io.BytesIO(payload))


class SandboxDockerEndpointTests(unittest.TestCase):
    def catalog(self, platform):
        return {"profile": {"artifacts": {"system-helper": {"platform": sandbox_recipe.PLATFORMS[platform]}},
                            "services": {"identity": {"arguments": ["--issuer", "http://localhost:17401"], "ports": {}},
                                         "studio": {"environment": {}, "ports": {}}}},
                "order": ["identity", "studio"], "readiness": {}}

    def test_new_sandbox_keeps_docker_overrides_out_of_native_inputs(self):
        for platform in sandbox_recipe.PLATFORMS:
            original = self.catalog(platform)
            result = sandbox_recipe.compose(original, platform, chief=False)
            self.assertEqual(result["profile"]["services"]["openshell-gateway"]["inheritEnvironment"],
                             ["HOME"])
            self.assertEqual(result["profile"]["services"]["sandbox-access"]["inheritEnvironment"], [])
            self.assertNotIn("openshell-gateway", original["profile"]["services"])

    def test_retained_sandbox_refreshes_old_key_migration_initializers(self):
        for platform in sandbox_recipe.PLATFORMS:
            original = sandbox_recipe.compose(self.catalog(platform), platform, chief=False)
            original["profile"]["services"]["sandbox-owner"] = {"ports": {"http": 17424}}
            original["initialise"] = [item for item in original["initialise"]
                                      if item.get("arguments", [])[:2] != ["sandbox", "migrate-keys"]]
            prepare = next(item for item in original["initialise"] if item["service"] == "openshell-gateway")
            prepare["unlessExists"] = "config/sandbox/prepared.json"
            before = json.dumps(original, sort_keys=True)
            result = sandbox_recipe.compose(original, platform, chief=False)
            prepare = next(item for item in result["initialise"] if item["service"] == "openshell-gateway")
            self.assertEqual(prepare["unlessExists"], "config/sandbox/refresh-on-start")
            self.assertIn("--access", prepare["arguments"])
            migration = [item for item in result["initialise"]
                         if item.get("arguments", [])[:2] == ["sandbox", "migrate-keys"]]
            self.assertEqual(len(migration), 1)
            self.assertEqual(migration[0]["service"], "sandbox-owner")
            self.assertEqual(sandbox_recipe.compose(result, platform, chief=False), result)
            self.assertEqual(json.dumps(original, sort_keys=True), before)

    def test_retained_gateway_drops_the_docker_override_without_losing_other_choices(self):
        original = sandbox_recipe.compose(self.catalog("darwin-arm64"), chief=False)
        original["profile"]["services"]["openshell-gateway"]["inheritEnvironment"] = ["HOME", "DOCKER_HOST", "CUSTOM"]
        result = sandbox_recipe.compose(original, chief=False)
        self.assertEqual(result["profile"]["services"]["openshell-gateway"]["inheritEnvironment"],
                         ["HOME", "CUSTOM"])
        self.assertEqual(original["profile"]["services"]["openshell-gateway"]["inheritEnvironment"], ["HOME", "DOCKER_HOST", "CUSTOM"])
        self.assertEqual(sandbox_recipe.compose(result, chief=False), result)


class PackagingTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.root = Path(self.temporary.name)
        self.repo = self.root / "source"
        self.repo.mkdir()
        for args in [["init", "-q"], ["config", "user.name", "Fixture"], ["config", "user.email", "fixture@example.invalid"]]:
            subprocess.run(["git", *args], cwd=self.repo, check=True)
        (self.repo / "source.txt").write_text("original source\n")
        self.commit()
        self.baseline = portable.catalog()
        self.inputs = {}
        for name, artifact in self.baseline["profile"]["artifacts"].items():
            path = self.root / (name + ".tar.gz")
            bundle(path)
            artifact.update(sourceCommit=self.sha, sha256=recipe.sha(path), bytes=path.stat().st_size)
            self.inputs[name] = {"archive": str(path)}
        self.catalog = copy.deepcopy(self.baseline)
        components = {("postgres" if name == "postgresql" else name): {"version": "1.0.0", "source_commit": self.sha, "artifacts": {}}
                      for name in self.inputs}
        release = {"release_id": "r1", "generation": 1, "components": components, "feature_flags": {}, "targets": {}}
        self.manifest = {"schema_version": 1, "tracks": {name: copy.deepcopy(release) for name in recipe.TRACKS}}

    def tearDown(self):
        self.temporary.cleanup()

    def commit(self):
        subprocess.run(["git", "add", "."], cwd=self.repo, check=True)
        subprocess.run(["git", "commit", "-qm", "fixture"], cwd=self.repo, check=True)
        self.sha = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=self.repo, text=True).strip()
        self.tree = subprocess.check_output(["git", "rev-parse", "HEAD^{tree}"], cwd=self.repo, text=True).strip()

    def changed_payload(self, name="studio", payload=MACHO):
        (self.repo / "source.txt").write_text("changed source\n")
        self.commit()
        self.manifest["tracks"]["general-release"]["components"][name]["source_commit"] = self.sha
        root = self.root / "payload"
        (root / "bin").mkdir(parents=True)
        (root / "bin/service").write_bytes(payload)
        (root / "bin/service").chmod(0o755)
        receipt = {"schemaVersion": 1, "artifact": name, "platform": recipe.PLATFORM,
                   "sourceCommit": self.sha, "inputs": [{"sourceCommit": self.sha, "sourceTree": self.tree}],
                   "files": recipe.files(root)}
        path = self.root / "receipt.json"
        path.write_text(json.dumps(receipt))
        self.inputs[name] = {"payload": str(root), "receipt": str(path), "repository": str(self.repo)}
        return root, path

    def test_plan_retains_the_complete_existing_product(self):
        before = copy.deepcopy(self.catalog)
        with patch.object(subprocess, "run", side_effect=AssertionError("plan executed a build")):
            result = recipe.plan(self.manifest, "general-release", self.catalog, self.baseline)
        self.assertEqual(set(result["components"]),
                         (set(self.baseline["profile"]["artifacts"]) - {"postgresql"}) | {"postgres"})
        self.assertEqual(self.catalog, before)
        self.assertTrue(all(row["action"] == "reuse" for row in result["components"].values()))
        self.assertFalse(result["runtime_qualified"])

    def test_retired_publisher_service_can_be_removed_from_the_baseline(self):
        self.baseline["profile"]["services"]["admission"]["executable"] = "bin/system-admission"
        self.catalog["profile"]["services"].pop("admission")
        self.catalog["order"].remove("admission")
        result = recipe.plan(self.manifest, "general-release", self.catalog, self.baseline)
        self.assertFalse(result["runtime_qualified"])
        self.assertNotIn("admission", recipe.normalized_catalog(self.baseline)["profile"]["services"])

    def test_unresolved_publisher_command_is_rejected_before_assembly(self):
        self.catalog["profile"]["services"]["studio"]["arguments"] = ["bin/system-worker"]
        with self.assertRaisesRegex(ValueError, "retired publisher reference"):
            recipe.plan(self.manifest, "general-release", self.catalog, self.baseline)

    def test_retirement_omits_native_admission_configuration(self):
        self.catalog["files"] = [
            {"path": "config/native-admission.json", "content": "{port:admission/http}"},
            {"path": "config/retained.json", "content": "retained"},
        ]
        original = copy.deepcopy(self.catalog)
        result = recipe.retire_publishers(self.catalog)
        self.assertEqual(result["files"], [{"path": "config/retained.json", "content": "retained"}])
        self.assertEqual(self.catalog, original)

    def test_every_port_reference_must_resolve_before_native_publication(self):
        self.catalog["files"] = [{"path": "config/kept.json", "content": "{port:missing/http}"}]
        with self.assertRaisesRegex(ValueError, "port reference"):
            recipe.retire_publishers(self.catalog)
        self.catalog["files"] = []
        studio = self.catalog["profile"]["services"]["studio"]
        studio["ports"] = {"http": 17410}
        studio["arguments"] = ["--port", "{port:http}"]
        recipe.retire_publishers(self.catalog)
        studio["arguments"] = ["--port", "{port:missing}"]
        with self.assertRaisesRegex(ValueError, "port reference"):
            recipe.retire_publishers(self.catalog)

    def test_retirement_preserves_historical_image_hashes(self):
        self.catalog["profile"]["services"]["admission"].update(
            artifact="system-helper", executable="bin/system-admission")
        images = {scope + "/core/deliver": {"keyByteHashesRechecked": copy.deepcopy(HISTORICAL_DELIVERY_HASHES)}
                  for scope in ("local", "standalone")}
        self.catalog["applications"]["manifest"]["images"] = images
        before = copy.deepcopy(self.catalog)
        result = recipe.retire_publishers(self.catalog)
        self.assertNotIn("admission", result["profile"]["services"])
        self.assertEqual(result["applications"]["manifest"]["images"], images)
        self.assertEqual(self.catalog, before)

    def test_historical_inventory_does_not_exempt_runtime_references(self):
        for extra in ({"entrypoint": ["/usr/local/bin/system-worker"]},
                      {"keyByteHashesRechecked": {"/usr/local/bin/system-worker": "run this"}}):
            with self.subTest(extra=extra):
                candidate = copy.deepcopy(self.catalog)
                candidate["applications"]["manifest"]["images"] = {"local/core/deliver": extra}
                with self.assertRaisesRegex(ValueError, "retired publisher reference"):
                    recipe.retire_publishers(candidate)
        for field in ("arguments", "environment"):
            candidate = copy.deepcopy(self.catalog)
            candidate["profile"]["services"]["studio"][field] = ["bin/system-admission"]
            with self.assertRaisesRegex(ValueError, "retired publisher reference"):
                recipe.retire_publishers(candidate)
        candidate = copy.deepcopy(self.catalog)
        candidate["files"].append({"path": "config/other.json", "content": '{"command":"bin/system-worker"}'})
        with self.assertRaisesRegex(ValueError, "retired publisher reference"):
            recipe.retire_publishers(candidate)

    def test_missing_pin_or_removed_service_does_not_reduce_scope(self):
        self.manifest["tracks"]["general-release"]["components"].pop("studio")
        with self.assertRaisesRegex(ValueError, "omits catalog components: studio"):
            recipe.plan(self.manifest, "general-release", self.catalog, self.baseline)
        self.catalog["profile"]["services"].pop("signals")
        self.catalog["order"].remove("signals")
        with self.assertRaisesRegex(ValueError, "remove existing services"):
            recipe.plan(self.manifest, "general-release", self.catalog, self.baseline)

    def test_dropped_discovery_run_composition_leaves_the_catalog(self):
        for catalog in (self.baseline, self.catalog):
            for name in ("horde", "codex", "runs"):
                catalog["profile"]["artifacts"][name] = copy.deepcopy(catalog["profile"]["artifacts"]["walgit"])
            for name, artifact in (("horde", "horde"), ("horde-setup", "horde"), ("runs", "runs")):
                catalog["profile"]["services"][name] = {"artifact": artifact, "executable": "bin/service", "arguments": []}
                catalog["order"].append(name)
                catalog["readiness"][name] = {"tcpPort": "http"}
            catalog["profile"]["services"]["agent"]["environment"] = {"PATH": "{artifact:codex}/bin:{artifact:walgit}/bin:/usr/bin"}
        planned = recipe.plan(self.manifest, "general-release", self.catalog, self.baseline)
        self.assertFalse({"horde", "codex", "runs"} & set(planned["components"]))
        result = recipe.retire_publishers(self.catalog)
        self.assertFalse({"horde", "horde-setup", "runs"} & (set(result["profile"]["services"]) | set(result["order"]) | set(result["readiness"])))
        self.assertFalse({"horde", "codex", "runs"} & set(result["profile"]["artifacts"]))
        self.assertEqual(result["profile"]["services"]["agent"]["environment"]["PATH"], "{artifact:walgit}/bin:/usr/bin")
        self.assertEqual(recipe.retire_publishers(self.catalog, drop_composition=False)["profile"]["services"].keys(),
                         self.catalog["profile"]["services"].keys())

    def python_launcher(self, interpreter="python3", runtime=False):
        path = Path(self.inputs["zitadel"]["archive"])
        payload = b"print('identity launcher')\n"
        with tarfile.open(path, "w:gz") as archive:
            member = tarfile.TarInfo("bin/service")
            member.size, member.mode = len(payload), 0o644
            archive.addfile(member, io.BytesIO(payload))
        for catalog in (self.baseline, self.catalog):
            artifact = catalog["profile"]["artifacts"]["zitadel"]
            artifact.update(sha256=recipe.sha(path), bytes=path.stat().st_size)
            service = catalog["profile"]["services"]["identity"]
            if interpreter is not None:
                service["interpreter"] = interpreter
            if runtime:
                service["runtimeExecutable"] = "bin/service"

    def test_explicit_python_launcher_preserves_readable_script_mode(self):
        self.python_launcher()
        output = self.root / "python-release"
        result = recipe.assemble(self.manifest, "general-release", self.catalog, self.baseline, self.inputs, output)
        artifact = result["profile"]["artifacts"]["zitadel"]
        with tarfile.open(output / artifact["archive"]) as archive:
            self.assertEqual(archive.getmember("bin/service").mode, 0o644)
        self.assertEqual(result["profile"]["services"]["identity"]["interpreter"], "python3")

    def test_readable_native_executable_remains_rejected(self):
        self.python_launcher(interpreter=None)
        with self.assertRaisesRegex(ValueError, "service executable missing"):
            recipe.assemble(self.manifest, "general-release", self.catalog, self.baseline, self.inputs, self.root / "native")

    def test_python_interpreter_does_not_exempt_runtime_binary(self):
        self.python_launcher(runtime=True)
        with self.assertRaisesRegex(ValueError, "service executable missing"):
            recipe.assemble(self.manifest, "general-release", self.catalog, self.baseline, self.inputs, self.root / "runtime")

    def test_unsupported_interpreter_is_rejected(self):
        self.python_launcher(interpreter="python2")
        with self.assertRaisesRegex(ValueError, "unsupported native interpreter"):
            recipe.assemble(self.manifest, "general-release", self.catalog, self.baseline, self.inputs, self.root / "unsupported")

    def test_reused_archives_are_identical_and_topology_stays_owned_by_catalog(self):
        output = self.root / "release"
        result = recipe.assemble(self.manifest, "general-release", self.catalog, self.baseline, self.inputs, output)
        expected_services = copy.deepcopy(self.baseline["profile"]["services"])
        expected_services["postgres"]["artifact"] = "postgres"
        self.assertEqual(result["profile"]["services"], expected_services)
        self.assertEqual(result["applications"]["manifest"]["applications"]["agent"]["local"]["sourceRevision"],
                         self.baseline["applications"]["manifest"]["applications"]["agent"]["local"]["sourceRevision"])
        self.assertEqual(set(result["applications"]["manifest"]["assets"]),
                         {item["archive"] for item in result["profile"]["artifacts"].values()})
        self.assertEqual(result["order"], self.baseline["order"])
        for name, artifact in result["profile"]["artifacts"].items():
            self.assertEqual((output / artifact["archive"]).read_bytes(), Path(self.inputs["postgresql" if name == "postgres" else name]["archive"]).read_bytes())
        self.assertFalse(recipe.load(output / "assembly-receipt.json")["runtime_qualified"])
        with self.assertRaisesRegex(ValueError, "new absolute directory"):
            recipe.assemble(self.manifest, "general-release", self.catalog, self.baseline, self.inputs, output)

    def test_all_input_checks_precede_output_creation(self):
        Path(self.inputs["studio"]["archive"]).write_bytes(b"changed")
        output = self.root / "release"
        with self.assertRaisesRegex(ValueError, "checksum or size"):
            recipe.assemble(self.manifest, "general-release", self.catalog, self.baseline, self.inputs, output)
        self.assertFalse(output.exists())

    def test_same_source_does_not_override_an_existing_target_digest(self):
        pin = self.manifest["tracks"]["general-release"]["components"]["studio"]
        pin["artifacts"][recipe.TARGET] = {"sha256":"f" * 64,"bytes":1}
        result = recipe.plan(self.manifest,"general-release",self.catalog,self.baseline)
        self.assertEqual(result["components"]["studio"]["action"],"assemble-owning-build")
        with self.assertRaisesRegex(ValueError,"owning build receipt"):
            recipe.assemble(self.manifest,"general-release",self.catalog,self.baseline,self.inputs,self.root / "wrong-pin")
        self.assertFalse((self.root / "wrong-pin").exists())

    def test_changed_component_requires_owning_source_and_inventory(self):
        root, receipt_path = self.changed_payload()
        output = self.root / "release"
        result = recipe.assemble(self.manifest, "general-release", self.catalog, self.baseline, self.inputs, output)
        self.assertEqual(result["profile"]["artifacts"]["studio"]["sourceCommit"], self.sha)
        self.assertEqual((output / result["profile"]["artifacts"]["agent"]["archive"]).read_bytes(), Path(self.inputs["agent"]["archive"]).read_bytes())
        receipt = recipe.load(receipt_path)
        receipt["inputs"][0]["sourceTree"] = "0" * 40
        receipt_path.write_text(json.dumps(receipt))
        with self.assertRaisesRegex(ValueError, "source tree differs"):
            recipe.assemble(self.manifest, "general-release", self.catalog, self.baseline, self.inputs, self.root / "wrong-source")
        receipt["inputs"][0]["sourceTree"] = self.tree
        receipt_path.write_text(json.dumps(receipt))
        (root / "bin/service").write_bytes(MACHO + b"unrecorded")
        with self.assertRaisesRegex(ValueError, "recorded inventory"):
            recipe.assemble(self.manifest, "general-release", self.catalog, self.baseline, self.inputs, self.root / "changed-files")

    def test_foreign_executables_private_state_and_links_are_rejected(self):
        root, _ = self.changed_payload(payload=b"\x7fELF" + b"\0" * 32)
        with self.assertRaisesRegex(ValueError, "foreign or universal"):
            recipe.assemble(self.manifest, "general-release", self.catalog, self.baseline, self.inputs, self.root / "foreign")
        (root / "state.sqlite").write_bytes(b"private")
        with self.assertRaisesRegex(ValueError, "private runtime"):
            recipe.files(root)
        (root / "state.sqlite").unlink()
        (root / "link").symlink_to(self.root)
        with self.assertRaisesRegex(ValueError, "link or special"):
            recipe.files(root)

    def test_build_folder_links_are_rejected_for_every_new_mac_binary(self):
        build = "/private/tmp/builder/work-postgres/postgres-prefix/lib/libpq.5.dylib"
        relocatable = macho((0xC, "@rpath/libpq.5.dylib"), (0xC, "/usr/lib/libSystem.B.dylib"),
                            (0xC, "/System/Library/Frameworks/Security.framework/Versions/A/Security"),
                            (0x8000001C, "@loader_path/../lib"))
        self.assertEqual(recipe.macho_links(self.write_binary("relocatable-binary", relocatable)),
                         [("load", "@rpath/libpq.5.dylib"), ("load", "/usr/lib/libSystem.B.dylib"),
                          ("load", "/System/Library/Frameworks/Security.framework/Versions/A/Security"),
                          ("rpath", "@loader_path/../lib")])
        root, receipt = self.changed_payload()

        def binary(data):
            (root / "bin/service").write_bytes(data)
            value = json.loads(receipt.read_text())
            value["files"] = recipe.files(root)
            receipt.write_text(json.dumps(value))

        for name, links in (("load", [(0xC, build)]), ("weak", [(0x80000018, "/opt/homebrew/lib/libz.dylib")]),
                            ("id", [(0xD, build)]), ("rpath", [(0x8000001C, "/private/tmp/builder/lib")])):
            with self.subTest(name):
                binary(macho(*links))
                with self.assertRaisesRegex(ValueError, "links outside macOS"):
                    recipe.assemble(self.manifest, "general-release", self.catalog, self.baseline, self.inputs,
                                    self.root / ("linked-" + name))
        binary(relocatable)
        recipe.assemble(self.manifest, "general-release", self.catalog, self.baseline, self.inputs, self.root / "relocatable")

    def write_binary(self, name, data):
        path = self.root / name
        path.write_bytes(data)
        return path

    def test_shipped_secrets_are_rejected_and_home_or_build_paths_pass(self):
        root, receipt = self.changed_payload()
        work = "/private/tmp/builder-x/work-postgres"
        value = json.loads(receipt.read_text())
        value["inputs"][0]["buildSteps"] = [{"cwd": work, "command": ["make"]}]

        def text(name, data):
            (root / name).parent.mkdir(parents=True, exist_ok=True)
            (root / name).write_bytes(data)
            value["files"] = recipe.files(root)
            receipt.write_text(json.dumps(value))

        # Build folders, home folders and user names name a developer, not a credential.
        text("lib/pkgconfig/libpq.pc", b"prefix=" + work.encode() + b"/postgres-prefix\nbuilt by someone\n")
        text("bin/tool.dat", b"\x00\x01binary /Users/someone/.cargo/registry/src/lib.rs")
        recipe.assemble(self.manifest, "general-release", self.catalog, self.baseline, self.inputs, self.root / "paths-ok")
        # A fake token (built here, in the real format) is refused, and the report hides it.
        token = "gh" + "p_" + hashlib.sha256(b"not a real token").hexdigest()[:36]
        text("share/notes.txt", b"token " + token.encode() + b"\n")
        with self.assertRaisesRegex(ValueError, "payload carries a secret: studio: share/notes.txt carries a github token") as raised:
            recipe.assemble(self.manifest, "general-release", self.catalog, self.baseline, self.inputs, self.root / "secret")
        self.assertNotIn(token[8:], str(raised.exception))

    def test_new_archives_have_deterministic_bytes(self):
        self.changed_payload()
        outputs = [self.root / "one", self.root / "two"]
        results = [recipe.assemble(self.manifest, "general-release", self.catalog, self.baseline, self.inputs, output) for output in outputs]
        self.assertEqual(results[0], results[1])
        artifact = results[0]["profile"]["artifacts"]["studio"]["archive"]
        self.assertEqual((outputs[0] / artifact).read_bytes(), (outputs[1] / artifact).read_bytes())

    def test_changed_payload_during_archiving_is_not_published(self):
        root, _ = self.changed_payload()
        original = recipe.archive
        def concurrent_change(payload, inventory, output):
            (root / "bin/service").write_bytes(b"\x00" + MACHO[1:])
            return original(payload, inventory, output)
        with patch.object(recipe, "archive", concurrent_change), self.assertRaisesRegex(ValueError, "size differs|changed during"):
            recipe.assemble(self.manifest,"general-release",self.catalog,self.baseline,self.inputs,self.root / "changed-during")
        self.assertFalse((self.root / "changed-during").exists())

    def openshell_payload(self, version="0.1.6-system.1"):
        root = self.root / "openshell"
        (root / "bin").mkdir(parents=True)
        inputs = []
        for role, executable in recipe.openshell_roles(version).items():
            asset = executable + "-aarch64-apple-darwin.tar.gz"
            path = self.root / asset
            bundle(path, executable)
            (root / "bin" / executable).write_bytes(MACHO)
            (root / "bin" / executable).chmod(0o755)
            inputs.append({"role":role,"asset":asset,"path":str(path),
                           "sha256":recipe.sha(path),"bytes":path.stat().st_size})
        row = {"version":version,"source_commit":self.sha,"artifacts":{}}
        receipt = {"schemaVersion":1,"artifact":"openshell","platform":recipe.PLATFORM,
                   "version":version,"sourceCommit":self.sha,"inputs":inputs,"files":recipe.files(root)}
        return root, row, receipt

    def test_openshell_normalization_is_bound_to_both_owning_release_archives(self):
        root, row, receipt = self.openshell_payload()
        recipe.owning_payload("openshell", row, root, receipt, self.repo, self.catalog)
        (root / "bin/openshell").write_bytes(MACHO + b"changed")
        receipt["files"] = recipe.files(root)
        with self.assertRaisesRegex(ValueError, "differs from owning archive"):
            recipe.owning_payload("openshell", row, root, receipt, self.repo, self.catalog)

    def test_newer_openshell_release_requires_its_docker_driver_archive(self):
        root, row, receipt = self.openshell_payload(version="0.1.11-system.1")
        self.assertEqual({item["role"] for item in receipt["inputs"]}, {"cli", "gateway", "driver-docker"})
        recipe.owning_payload("openshell", row, root, receipt, self.repo, self.catalog)
        without = [item for item in receipt["inputs"] if item["role"] != "driver-docker"]
        with self.assertRaisesRegex(ValueError, "CLI and gateway"):
            recipe.owning_payload("openshell", row, root, {**receipt, "inputs": without}, self.repo, self.catalog)

    def test_openshell_retains_the_managed_build_source_binding(self):
        root, row, receipt = self.openshell_payload()
        tree = subprocess.check_output(['git', 'rev-parse', self.sha + '^{tree}'], cwd=self.repo, text=True).strip()
        receipt['inputs'].append({'buildId': 'b' * 64, 'sourceCommit': self.sha, 'sourceTree': tree})
        recipe.owning_payload('openshell', row, root, receipt, self.repo, self.catalog)
        receipt['inputs'][-1]['sourceCommit'] = 'c' * 40
        with self.assertRaisesRegex(ValueError, 'source differs'):
            recipe.owning_payload('openshell', row, root, receipt, self.repo, self.catalog)

    def test_changed_openshell_release_uses_selected_manifest_version_and_source(self):
        (self.repo / "source.txt").write_text("future OpenShell source")
        self.commit()
        root, row, receipt = self.openshell_payload(version="0.2.0-system.2")
        self.manifest["tracks"]["general-release"]["components"]["openshell"] = row
        self.catalog["profile"]["artifacts"]["openshell"] = {}
        self.catalog["profile"]["services"]["openshell"] = {"artifact":"openshell","executable":"bin/openshell"}
        self.catalog["order"].append("openshell")
        path = self.root / "openshell-receipt.json"
        path.write_text(json.dumps(receipt))
        self.inputs["openshell"] = {"payload":str(root),"receipt":str(path),"repository":str(self.repo)}
        output = self.root / "future-release"
        result = recipe.assemble(self.manifest,"general-release",self.catalog,self.baseline,self.inputs,output)
        self.assertEqual(result["profile"]["artifacts"]["openshell"]["sourceCommit"],self.sha)
        proof = recipe.load(output / "assembly-receipt.json")["artifacts"]["openshell"]
        self.assertEqual(proof["version"],"0.2.0-system.2")
        self.assertFalse(recipe.load(output / "assembly-receipt.json")["runtime_qualified"])

    def test_openshell_provenance_must_match_selected_version_source_and_both_roles(self):
        root, row, receipt = self.openshell_payload()
        for field, value in (("version","other-version"),("sourceCommit","0" * 40)):
            changed = {**receipt,field:value}
            with self.assertRaisesRegex(ValueError,"identity differs|version differs"):
                recipe.owning_payload("openshell",row,root,changed,self.repo,self.catalog)
        for acquisitions in (receipt["inputs"][:1], [receipt["inputs"][0]] * 2):
            with self.assertRaisesRegex(ValueError,"CLI and gateway"):
                recipe.owning_payload("openshell",row,root,{**receipt,"inputs":acquisitions},self.repo,self.catalog)
        changed = copy.deepcopy(receipt)
        changed["inputs"][0]["sha256"] = "0" * 64
        with self.assertRaisesRegex(ValueError,"checksum or size"):
            recipe.owning_payload("openshell",row,root,changed,self.repo,self.catalog)

    def legacy_postgres(self):
        archive = Path(self.inputs["postgresql"]["archive"])
        self.baseline["profile"]["services"]["postgres"] = {
            "artifact":"postgresql", "executable":"bin/service", "arguments":["-D","{state}/data/postgresql"],
            "stateDirectories":["data/postgresql"]}
        self.baseline["initialise"] = [{"artifact":"postgresql","arguments":["{state}/data/postgresql"],
                                        "unlessExists":"data/postgresql/PG_VERSION"}]
        self.catalog = copy.deepcopy(self.baseline)
        self.manifest["tracks"]["general-release"]["components"]["postgres"] = {
            "version":"17.11","source_commit":self.sha,"artifacts":{}}
        self.inputs["postgresql"] = {"archive":str(archive)}
        return archive

    def test_postgres_alias_preserves_archive_bytes_and_storage_paths(self):
        original = self.legacy_postgres()
        before = copy.deepcopy(self.catalog)
        output = self.root / "postgres-release"
        result = recipe.assemble(self.manifest,"general-release",self.catalog,self.baseline,self.inputs,output)
        self.assertEqual(self.catalog,before)
        self.assertNotIn("postgresql",result["profile"]["artifacts"])
        archive = result["profile"]["artifacts"]["postgres"]
        self.assertEqual((output / archive["archive"]).read_bytes(),original.read_bytes())
        self.assertEqual(result["profile"]["services"]["postgres"],
                         {**before["profile"]["services"]["postgres"],"artifact":"postgres"})
        self.assertEqual(result["initialise"],[{**before["initialise"][0],"artifact":"postgres"}])
        proof = recipe.load(output / "assembly-receipt.json")
        self.assertEqual(proof["artifact_aliases"],{"postgresql":"postgres"})
        self.assertEqual(proof["artifacts"]["postgres"]["artifact_id"],"postgresql")

    def test_canonical_postgres_keeps_its_dependency_kind_in_portable_release(self):
        payload = portable.build(recipe.normalized_catalog(self.catalog))
        self.assertEqual(payload["artifacts"]["postgres"]["kind"],"dependency")

    def test_postgres_alias_preserves_owning_receipt_identity(self):
        self.legacy_postgres()
        root, path = self.changed_payload(name="postgres")
        receipt = recipe.load(path)
        receipt["artifact"] = "postgresql"
        path.write_text(json.dumps(receipt))
        del self.inputs["postgresql"]
        output = self.root / "new-postgres"
        result = recipe.assemble(self.manifest,"general-release",self.catalog,self.baseline,self.inputs,output)
        self.assertEqual(result["profile"]["artifacts"]["postgres"]["sourceCommit"],self.sha)
        receipt["artifact"] = "unrelated-database"
        path.write_text(json.dumps(receipt))
        with self.assertRaisesRegex(ValueError,"identity differs"):
            recipe.assemble(self.manifest,"general-release",self.catalog,self.baseline,self.inputs,self.root / "wrong-db")

    def test_postgres_alias_rejects_ambiguous_catalog_or_inputs(self):
        self.legacy_postgres()
        self.catalog["profile"]["artifacts"]["postgres"] = copy.deepcopy(self.catalog["profile"]["artifacts"]["postgresql"])
        with self.assertRaisesRegex(ValueError,"ambiguous.*postgres"):
            recipe.plan(self.manifest,"general-release",self.catalog,self.baseline)
        del self.catalog["profile"]["artifacts"]["postgres"]
        self.inputs["postgres"] = self.inputs["postgresql"]
        with self.assertRaisesRegex(ValueError,"ambiguous.*postgres"):
            recipe.assemble(self.manifest,"general-release",self.catalog,self.baseline,self.inputs,self.root / "both")
        components = self.manifest["tracks"]["general-release"]["components"]
        components["postgresql"] = components["postgres"]
        with self.assertRaisesRegex(ValueError,"ambiguous postgres component pins"):
            recipe.plan(self.manifest,"general-release",self.catalog,self.baseline)

    def test_owning_identity_augmentation_retains_canonical_postgres_reference(self):
        self.catalog["profile"]["services"]["postgres"]["ports"] = {"http": 17432}
        path = Path(__file__).resolve().parents[1] / "apps/studio/deploy/identity/assemble-native.py"
        spec = importlib.util.spec_from_file_location("identity_assembler",path)
        identity = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(identity)
        archive = self.root / "identity.tar.gz"
        receipt = {"upstreamCommit":identity.boot.REVISION,"loopbackOnly":True,
                   "binarySha256":hashlib.sha256(MACHO).hexdigest(),"platform":recipe.PLATFORM}
        with tarfile.open(archive,"w:gz") as output:
            for name, content in {"bin/zitadel":MACHO,"bin/run.py":b"# fixture\n",
                                  "bin/identity-pin.json":json.dumps({"version":identity.boot.VERSION,
                                                                      "revision":identity.boot.REVISION}).encode(),
                                  "identity-build.json":json.dumps(receipt).encode()}.items():
                member = tarfile.TarInfo(name)
                member.size, member.mode = len(content), 0o755
                output.addfile(member,io.BytesIO(content))
        augmented = identity.assemble(self.catalog,archive,"http://localhost:17410",17481)
        normalized = recipe.normalized_catalog(augmented)
        self.assertIn("{artifact:postgres}/bin/psql",normalized["profile"]["services"]["identity"]["arguments"])
        self.assertIn("{artifact:postgresql}/bin/psql",augmented["profile"]["services"]["identity"]["arguments"])
        self.assertEqual(normalized["files"],augmented["files"])
        self.assertIn("password={config:postgres.POSTGRES_PASSWORD}",normalized["files"][-1]["content"])

    def test_agent_cannot_change_the_existing_local_model_identity(self):
        root, path = self.changed_payload()
        package = root / "agent-package"
        package.mkdir()
        execution = {"profile":"local","sandboxBackend":"process","modelProvider":"chatgpt",
                     "modelId":"gpt-6.1-sol","contextWindowTokens":32768}
        manifest = {"source":{"gitCommit":self.sha,"dirty":False},
                    "platform":{"os":"Darwin","architecture":"arm64","rustTarget":"aarch64-apple-darwin"},
                    "build":{"execution":{**execution,"modelProvider":"vertex"}}}
        (package / "manifest.json").write_text(json.dumps(manifest))
        receipt = recipe.load(path)
        receipt.update(artifact="agent",files=recipe.files(root))
        catalog = copy.deepcopy(self.catalog)
        catalog["applications"]["agentPath"] = "agent-package"
        catalog["applications"]["manifest"]["applications"]["agent"]["local"]["execution"] = execution
        with self.assertRaisesRegex(ValueError,"execution identity differs"):
            recipe.owning_payload("agent",{"version":"1.0.0","source_commit":self.sha},root,receipt,self.repo,catalog)

    def test_mac_controller_does_not_claim_a_missing_or_mislabeled_linux_node(self):
        root, path = self.changed_payload()
        receipt = recipe.load(path)
        receipt["artifact"] = "openshell-kata"
        row = {"version":"1.0.0","source_commit":self.sha}
        with self.assertRaisesRegex(ValueError,"Linux ARM64 node identity"):
            recipe.owning_payload("openshell-kata",row,root,receipt,self.repo,self.catalog)
        receipt["node"] = {"platform":recipe.PLATFORM,"source_commit":self.sha,"archive":"node.tar.gz"}
        with self.assertRaisesRegex(ValueError,"Linux ARM64 node identity"):
            recipe.owning_payload("openshell-kata",row,root,receipt,self.repo,self.catalog)

    def test_duplicate_metadata_and_partial_inputs_are_rejected(self):
        path = self.root / "duplicate.json"
        path.write_text('{"track":1,"track":2}')
        with self.assertRaisesRegex(ValueError, "duplicate"):
            recipe.load(path)
        inputs = {key:value for key,value in self.inputs.items() if key != "agent"}
        with self.assertRaisesRegex(ValueError, "exactly the complete"):
            recipe.assemble(self.manifest, "general-release", self.catalog, self.baseline, inputs, self.root / "partial")
        self.catalog["profile"]["artifacts"]["../outside"] = {}
        with self.assertRaisesRegex(ValueError, "archive identifier"):
            recipe.plan(self.manifest,"general-release",self.catalog,self.baseline)


if __name__ == "__main__":
    unittest.main()
