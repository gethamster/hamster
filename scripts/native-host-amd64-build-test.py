#!/usr/bin/env python3
import importlib.util
import io
import json
from pathlib import Path
import tarfile
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("native_host_build", Path(__file__).with_name("native-host-amd64-build.py"))
build = importlib.util.module_from_spec(spec)
spec.loader.exec_module(build)


class SourceBuildTests(unittest.TestCase):
    def test_walgit_rejects_git_without_multi_pack_reuse_before_copying(self):
        with tempfile.TemporaryDirectory() as temporary:
            for version in ("git version 2.43.0", "unexpected version"):
                with self.subTest(version=version), patch.object(build, "capture", return_value=version), \
                        patch.object(build, "copy_binary") as copy, self.assertRaisesRegex(ValueError, "Git 2.47"):
                    build.stage_walgit_tools(Path(temporary))
                copy.assert_not_called()

    def test_only_walgit_wrappers_turn_off_multi_pack_reuse(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "bin").mkdir()
            for tool in ("walgit-server", "git"):
                (root / "bin" / tool).write_text("binary")
                build.wrap_tool(root, tool, git=True, single_pack_reuse=tool == "walgit-server")
            override = "export GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=pack.allowPackReuse GIT_CONFIG_VALUE_0=single"
            self.assertIn(override, (root / "bin/walgit-server").read_text().splitlines())
            self.assertNotIn("GIT_CONFIG_COUNT", (root / "bin/git").read_text())

    def test_agent_build_uses_selected_model_and_context(self):
        execution = {'profile':'local','sandboxBackend':'process','modelProvider':'openai',
                     'modelId':'qualified-model','contextWindowTokens':65536}
        commands = build.commands('agent', execution)
        argv = commands[0][1]
        self.assertEqual(argv[argv.index('--model-provider')+1], 'openai')
        self.assertEqual(argv[argv.index('--model-id')+1], 'qualified-model')
        self.assertEqual(argv[argv.index('--context-window')+1], '65536')
        with self.assertRaises(ValueError):
            build.commands('agent', {**execution, 'sandboxBackend':'openshell'})

    def agent_archive(self,base,members=None):
        name="system-agent-0.1.0-"+build.producer.TARGET
        archive=base / (name+".tar.gz")
        with tarfile.open(archive,"w:gz") as output:
            for relative,data,kind,link in members or [("bin/system-agent",b"binary",tarfile.REGTYPE,""),
                ("manifest.json",b"{}",tarfile.REGTYPE,"")]:
                member=tarfile.TarInfo(name+"/"+relative)
                member.type,member.linkname=kind,link
                if kind==tarfile.REGTYPE: member.size=len(data)
                member.mode=0o755
                output.addfile(member,io.BytesIO(data) if kind==tarfile.REGTYPE else None)
        archive.with_suffix(".gz.sha256").write_text(build.producer.sha(archive)+"  "+archive.name+"\n")
        return archive,name

    def test_agent_owning_archive_materializes_without_rebuilding_software(self):
        with tempfile.TemporaryDirectory() as temporary:
            base=Path(temporary);archive,name=self.agent_archive(base)
            manifest={"source":{"gitCommit":"a"*40},"artifacts":{"nativeDeploymentId":"build:owned"}}
            with patch.object(build,"verify_owned_agent",return_value=manifest):
                root,receipt=build.materialize_agent_package(base,base / "source","a"*40,build.producer.sha(archive))
            self.assertEqual(root,base / name)
            self.assertEqual((root / "bin/system-agent").read_bytes(),b"binary")
            self.assertEqual(receipt["sha256"],build.producer.sha(archive))
            self.assertEqual(receipt["sourceCommit"],"a"*40)
            with patch.object(build,"verify_owned_agent") as verifier,self.assertRaisesRegex(ValueError,"SHA"):
                build.materialize_agent_package(base,base / "source","a"*40,"b"*64)
            verifier.assert_not_called()

    def test_agent_archive_rejects_links_traversal_and_duplicate_paths(self):
        cases=[[("../escape",b"",tarfile.REGTYPE,"")],[("link",b"",tarfile.SYMTYPE,"bin/system-agent")],
               [("device",b"",tarfile.CHRTYPE,"")],[("same",b"a",tarfile.REGTYPE,""),("same",b"b",tarfile.REGTYPE,"")]]
        for members in cases:
            with self.subTest(members=members),tempfile.TemporaryDirectory() as temporary:
                base=Path(temporary);archive,name=self.agent_archive(base,members)
                with self.assertRaises(ValueError): build.extract_owned_agent(archive,base / "extract",name)

    def test_agent_archive_expansion_is_bounded_before_any_payload_is_written(self):
        with tempfile.TemporaryDirectory() as temporary:
            base=Path(temporary);name="system-agent-0.1.0-"+build.producer.TARGET
            member=tarfile.TarInfo(name+"/oversized")
            member.size=4*1024**3+1
            archive=base / "oversized.tar"
            archive.write_bytes(member.tobuf(format=tarfile.GNU_FORMAT)+b"\0"*1024)
            with self.assertRaisesRegex(ValueError,"bounds"):
                build.extract_owned_agent(archive,base / "output",name)
            self.assertFalse((base / "output" / name / "oversized").exists())

    def native_file(self,path,extra=b""):
        path.parent.mkdir(parents=True,exist_ok=True)
        path.write_bytes(b"\x7fELF\x02\x01"+b"\0"*12+b"\x3e\0"+extra)
        path.chmod(0o755)

    def test_bundles_verified_vendor_runpath_libraries_without_rewriting_elfs(self):
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary)
            binary=root / "app/addon/sharp.node"
            library=root / "app/vendor/libvips-cpp.so.8.18.6"
            self.native_file(binary)
            self.native_file(library,b"vendor")
            original=binary.read_bytes(),library.read_bytes()
            def capture(argv,cwd):
                if argv[0]=="ldconfig": return ""
                if Path(argv[-1])==binary: return "(NEEDED) Shared library: [libvips-cpp.so.8.18.6]\n(RUNPATH) Library runpath: [$ORIGIN/../vendor]"
                return ""
            with patch.object(build,"capture",side_effect=capture): build.bundle_libraries(root)
            self.assertFalse((root / "lib/libvips-cpp.so.8.18.6").exists())
            self.assertEqual((binary.read_bytes(),library.read_bytes()),original)

    def test_different_bytes_for_one_vendor_library_name_are_rejected(self):
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary)
            binary=root / "bin/app"
            self.native_file(binary)
            self.native_file(root / "a/libexample.so.1",b"one")
            self.native_file(root / "b/libexample.so.1",b"two")
            def capture(argv,cwd):
                return "(NEEDED) Shared library: [libexample.so.1]" if argv[0]=="readelf" and Path(argv[-1])==binary else ""
            with patch.object(build,"capture",side_effect=capture),self.assertRaisesRegex(ValueError,"Ambiguous"):
                build.bundle_libraries(root)

    def test_origin_runpath_cannot_escape_the_verified_artifact_root(self):
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary)
            binary=root / "bin/app"
            self.native_file(binary)
            def capture(argv,cwd):
                return "(NEEDED) Shared library: [libexample.so.1]\n(RUNPATH) Library runpath: [$ORIGIN/../../../outside]" if argv[0]=="readelf" else ""
            with patch.object(build,"capture",side_effect=capture),self.assertRaisesRegex(ValueError,"escapes"):
                build.bundle_libraries(root)

    def test_agent_uses_existing_packager_and_process_backend(self):
        commands = build.commands("agent")
        self.assertTrue(any("apps/agent/scripts/package.sh" in argv and "process" in argv and "local" in argv
                            for _, argv in commands))
        self.assertFalse(any("docker" in argv or "kubectl" in argv for _, argv in commands))

    def test_dropped_discovery_run_components_have_no_build(self):
        for name in ("bridge", "discovery", "horde", "runs"):
            with self.subTest(name=name), self.assertRaises(ValueError):
                build.commands(name)

    def test_unrecognized_components_fail_before_running_commands(self):
        with self.assertRaises(ValueError):
            build.commands("../shell")

    def test_payload_copy_dereferences_only_links_inside_owning_source(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary) / "source"
            root.mkdir()
            (root / "real").write_text("owned")
            (root / "alias").symlink_to("real")
            build.copy_plain(root, Path(temporary) / "output")
            self.assertFalse((Path(temporary) / "output/alias").is_symlink())
            (root / "external").symlink_to("/etc/passwd")
            with self.assertRaises(ValueError):
                build.copy_plain(root, Path(temporary) / "unsafe")

    def test_workspace_module_links_normalize_with_explicit_source_ownership(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary) / "source"
            (root / "node_modules").mkdir(parents=True)
            (root / "packages/owned").mkdir(parents=True)
            (root / "packages/owned/index.js").write_text("owned")
            (root / "node_modules/owned").symlink_to("../packages/owned")
            build.copy_plain(root / "node_modules", Path(temporary) / "output", owner=root)
            self.assertEqual((Path(temporary) / "output/owned/index.js").read_text(), "owned")

    def test_only_dangling_node_build_tool_links_may_be_omitted_with_a_receipt(self):
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary) / "source"
            (root / "node_modules/.bin").mkdir(parents=True)
            (root / "node_modules/.bin/which").symlink_to("../which/bin/which")
            omitted=build.copy_plain(root / "node_modules",Path(temporary) / "output",owner=root,allow_dangling_build_tools=True)
            self.assertEqual(omitted,[{"path":"node_modules/.bin/which","target":"../which/bin/which"}])
            (root / "node_modules/runtime").symlink_to("missing-runtime")
            with self.assertRaises(FileNotFoundError):
                build.copy_plain(root / "node_modules",Path(temporary) / "bad",owner=root,allow_dangling_build_tools=True)


if __name__ == "__main__":
    unittest.main()
