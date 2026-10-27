#!/usr/bin/env python3
import importlib.util
from pathlib import Path
import tempfile
import unittest

spec = importlib.util.spec_from_file_location("native_host_build", Path(__file__).with_name("native-host-amd64-build.py"))
build = importlib.util.module_from_spec(spec)
spec.loader.exec_module(build)


class SourceBuildTests(unittest.TestCase):
    def test_agent_uses_existing_packager_and_process_backend(self):
        commands = build.commands("agent")
        self.assertTrue(any("apps/agent/scripts/package.sh" in argv and "process" in argv and "local" in argv
                            for _, argv in commands))
        self.assertFalse(any("docker" in argv or "kubectl" in argv for _, argv in commands))

    def test_discovery_builds_owned_web_and_freezes_authored_snapshot(self):
        commands = build.commands("discovery")
        self.assertEqual(commands[0][0], "crates/adam-web")
        self.assertEqual(commands[0][1][0], "trunk")
        self.assertTrue(any("adam-compile" in argv for _, argv in commands))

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
