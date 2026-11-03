#!/usr/bin/env python3
"""Run module deployment boundary regressions without starting services."""
import json
from pathlib import Path
import sys
import subprocess
import unittest

ROOT = Path(__file__).resolve().parent.parent
MODULES = ("discovery", "delivery", "releases", "signals", "sandboxes", "foundations")


def services(module, profile="services"):
    return json.loads((ROOT / module / f"compose/{profile}.json").read_text())["services"]


def check_loopback(test, resources):
    for name, resource in resources.items():
        for port in resource.get("ports", []):
            test.assertTrue(port.startswith("127.0.0.1:"), f"{name}: {port}")


if __name__ == "__main__":
    subprocess.run([sys.executable, str(ROOT / "scripts/sync-signals-bundle.py")], check=True)
    # Tests import the helper by its module name even when this file is __main__.
    sys.modules["check_modules"] = sys.modules[__name__]
    suite = unittest.TestSuite()
    for module in MODULES:
        suite.addTests(unittest.TestLoader().discover(str(ROOT / module / "tests"), pattern="test_*.py"))
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    raise SystemExit(0 if result.wasSuccessful() else 1)
