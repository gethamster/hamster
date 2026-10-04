#!/usr/bin/env python3
"""Regression checks for grouped process lifetime and child environment isolation."""
import importlib.util
import json
import os
from pathlib import Path
import signal
import subprocess
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parents[2]
loader = importlib.util.spec_from_file_location("child_environment", ROOT / "distribution/runtime/environment.py")
environment = importlib.util.module_from_spec(loader)
loader.loader.exec_module(environment)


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

    def test_environment_preserves_json_dollars_and_different_database_owners(self):
        with tempfile.TemporaryDirectory() as directory:
            a, b = Path(directory) / "adam.env", Path(directory) / "native.env"
            a.write_text("ADAM_DB='/data/adam.db'\nGRANTS='" + json.dumps({"token": "$opaque'quote"}).replace("'", "'\\''") + "'\nMODE='loopback-compose'\n")
            b.write_text('ADAM_DB=/data/native.db\nGRANTS={"token":"$opaque\\\"quote"}\n')
            self.assertEqual(environment.read_environment(a)["MODE"], "loopback-compose")
            self.assertEqual(json.loads(environment.read_environment(a)["GRANTS"])["token"], "$opaque'quote")
            self.assertEqual(environment.read_environment(b, raw=True)["ADAM_DB"], "/data/native.db")
            script = ROOT / "distribution/runtime/environment.py"
            result = subprocess.check_output(["python3", str(script), f"shell:{a}", "--", "python3", "-c", "import os,json;print(json.dumps(dict(os.environ)))"], env={"PATH": os.environ["PATH"], "ADAM_DB": "foreign", "SYSTEM_SECRET": "do-not-forward"}, text=True)
            child = json.loads(result)
            self.assertEqual(child["ADAM_DB"], "/data/adam.db")
            self.assertNotIn("SYSTEM_SECRET", child)

    def test_raw_environment_preserves_exact_value_bytes(self):
        with tempfile.TemporaryDirectory() as directory:
            file = Path(directory) / "raw.env"
            file.write_text('KEY=  "quoted $opaque"  \nEMPTY=\n  # ignored comment\n')
            values = environment.read_environment(file, raw=True)
            self.assertEqual(values["KEY"], '  "quoted $opaque"  ')
            self.assertEqual(values["EMPTY"], "")

    def test_environment_rejects_shell_execution_and_invalid_records(self):
        with tempfile.TemporaryDirectory() as directory:
            file = Path(directory) / "config.env"
            file.write_text('KEY=$(touch /never-execute)\n')
            self.assertEqual(environment.read_environment(file)["KEY"], "$(touch /never-execute)")
            file.write_text('INVALID-KEY=x\n')
            with self.assertRaises(ValueError):
                environment.read_environment(file)


if __name__ == "__main__":
    unittest.main()
