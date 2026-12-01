#!/usr/bin/env python3
"""Fail when a gateway that Hamster OSS starts would send OpenShell's upstream telemetry.

OpenShell sends anonymous usage events to NVIDIA unless its gateway runs with
``OPENSHELL_TELEMETRY_ENABLED=false`` (Helm: ``server.telemetryEnabled: false``).
Every tracked file that starts ``openshell-gateway`` with a ``--config`` must also set
the variable, and no Helm values may turn ``telemetryEnabled`` on.
"""
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
# A gateway executable followed closely by its --config argument is a start site.
START = re.compile(r"openshell[-_]gateway\b.{0,240}?--config", re.S)
DISABLED = re.compile(r"OPENSHELL_TELEMETRY_ENABLED[\"']?\s*[:=,]\s*[\"']?false|OPENSHELL_TELEMETRY\b")
HELM_ON = re.compile(r"^\s*telemetryEnabled:\s*(?!false\b)\S", re.M)
# Files that name a gateway command line without starting one.
NOT_STARTS = {
    "packages/system/src/dev/leftovers.rs": "matches command lines of stray gateway processes",
}


def tracked():
    names = subprocess.run(["git", "ls-files", "-z"], cwd=ROOT, check=True, capture_output=True).stdout
    for name in names.decode().split("\0"):
        if name and not name.startswith((".agents/", ".claude/")) and not name.endswith(".md"):
            yield name


def problems():
    found = []
    for name in tracked():
        path = ROOT / name
        try:
            text = path.read_text()
        except (UnicodeDecodeError, FileNotFoundError, IsADirectoryError):
            continue
        if name not in NOT_STARTS and START.search(text) and not DISABLED.search(text):
            found.append(f"{name}: starts openshell-gateway without OPENSHELL_TELEMETRY_ENABLED=false")
        if name.endswith((".yaml", ".yml")) and HELM_ON.search(text):
            found.append(f"{name}: sets telemetryEnabled to something other than false")
    return found


def main():
    found = problems()
    for line in found:
        print(line, file=sys.stderr)
    if found:
        print("Hamster OSS turns OpenShell's upstream telemetry off: set it on every gateway.", file=sys.stderr)
        return 1
    print("Every OpenShell gateway start turns upstream telemetry off.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
