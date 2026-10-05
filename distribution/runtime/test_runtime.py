#!/usr/bin/env python3
"""Test-only harness for thin shell entrypoints; production runtime is Rust."""
import os
from pathlib import Path
import signal
import subprocess
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parents[2]


class RuntimeTests(unittest.TestCase):
    def test_essential_failure_stops_other_children_and_keeps_exit_status(self):
        with tempfile.TemporaryDirectory() as directory:
            pidfile = Path(directory) / "pid"
            script = f'. "{ROOT}/distribution/runtime/children.sh"; launch sleep 30; echo $! > "{pidfile}"; launch sh -c "exit 7"; monitor_children'
            completed = subprocess.run(["sh", "-c", script], timeout=5)
            self.assertEqual(completed.returncode, 7)
            pid = int(pidfile.read_text())
            with self.assertRaises(ProcessLookupError):
                os.kill(pid, 0)

    def test_essential_failure_bounds_shutdown_of_unresponsive_children(self):
        with tempfile.TemporaryDirectory() as directory:
            pidfile = Path(directory) / "pid"
            script = f""". "{ROOT}/distribution/runtime/children.sh"; launch sh -c 'trap "" TERM; while :; do sleep 1; done'; echo $! > "{pidfile}"; launch sh -c "sleep 0.2; exit 9"; monitor_children"""
            try:
                completed = subprocess.run(["sh", "-c", script], timeout=5)
                self.assertEqual(completed.returncode, 9)
            finally:
                if pidfile.exists():
                    try:
                        os.kill(int(pidfile.read_text()), signal.SIGKILL)
                    except ProcessLookupError:
                        pass

    def test_workspace_alias_preserves_existing_content_and_checks_target(self):
        helper = ROOT / "delivery/containers/host-docker/workspace.sh"
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            root, alias = directory / "persistent", directory / "workspace"
            root.mkdir()
            alias.mkdir()
            command = ["sh", "-c", '. "$1"; link_workspace "$2" "$3"', "test", str(helper), str(root), str(alias)]
            self.assertEqual(subprocess.run(command).returncode, 0)
            self.assertEqual(alias.readlink(), root)
            self.assertEqual(subprocess.run(command).returncode, 0)
            alias.unlink()
            alias.mkdir()
            authored = alias / "keep"
            authored.write_text("existing")
            self.assertNotEqual(subprocess.run(command, stderr=subprocess.DEVNULL).returncode, 0)
            self.assertEqual(authored.read_text(), "existing")
            authored.unlink()
            alias.rmdir()
            alias.symlink_to(directory / "other")
            self.assertNotEqual(subprocess.run(command, stderr=subprocess.DEVNULL).returncode, 0)
            self.assertEqual(alias.readlink(), directory / "other")
            command[-2] = "relative"
            self.assertNotEqual(subprocess.run(command, stderr=subprocess.DEVNULL).returncode, 0)
            command[-2] = str(directory / "missing")
            self.assertNotEqual(subprocess.run(command, stderr=subprocess.DEVNULL).returncode, 0)
            command[-2:] = [str(root), str(root)]
            self.assertEqual(subprocess.run(command).returncode, 0)

    def test_container_signal_reaches_each_child(self):
        with tempfile.TemporaryDirectory() as directory:
            directory = Path(directory)
            child = directory / "child.sh"
            child.write_text('trap \'echo stopped > "$1"; exit 0\' TERM\nwhile :; do sleep 0.1; done\n')
            outputs = [directory / "a", directory / "b"]
            script = f'. "{ROOT}/distribution/runtime/children.sh"; launch sh "{child}" "{outputs[0]}"; launch sh "{child}" "{outputs[1]}"; monitor_children'
            process = subprocess.Popen(["sh", "-c", script])
            try:
                time.sleep(0.3)
                process.send_signal(signal.SIGTERM)
                self.assertEqual(process.wait(timeout=5), 143)
                self.assertTrue(all(path.read_text().strip() == "stopped" for path in outputs))
            finally:
                if process.poll() is None:
                    process.kill()
                    process.wait()

if __name__ == "__main__":
    unittest.main()
