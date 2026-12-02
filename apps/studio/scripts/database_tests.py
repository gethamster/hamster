#!/usr/bin/env python3
"""Run Studio's database tests, each in its own process.

Database smokes set process-wide STUDIO_* variables for the code under test. Sharing one
test process lets one smoke's settings decide another's result, so each selected test
runs alone: the test binaries are built once, then every matching ignored test is
executed with --exact in a fresh process, in order.

Selection: every ignored test in the studio-db crate, and every ignored test whose name
contains postgres_ elsewhere in the workspace.

Each test thread gets the stack Studio's runtime threads have (`THREAD_STACK_SIZE` in
server/src/cli.rs, 8 MiB). Rust's default for a test thread is 2 MiB, which an unoptimised
System MCP call can overflow although Studio itself does not.
"""

import json
import os
import subprocess
import sys
import time
from pathlib import Path

SERVER = Path(__file__).resolve().parents[1] / "server"
STUDIO_THREAD_STACK = str(8 << 20)


def binaries():
    """Each test executable with the package that built it."""
    build = subprocess.run(
        ["cargo", "test", "--manifest-path", str(SERVER / "Cargo.toml"), "--locked",
         "--workspace", "--no-run", "--message-format=json"],
        check=True, text=True, stdout=subprocess.PIPE)
    found = []
    for line in build.stdout.splitlines():
        message = json.loads(line) if line.startswith("{") else {}
        if (message.get("reason") == "compiler-artifact" and message.get("executable")
                and message.get("profile", {}).get("test")):
            found.append((message["executable"], Path(message["manifest_path"]).parent,
                          message["target"]["name"]))
    return found


def ignored(executable):
    listing = subprocess.run([executable, "--list", "--ignored", "--format", "terse"],
                             check=True, text=True, capture_output=True)
    return [line.removesuffix(": test") for line in listing.stdout.splitlines()
            if line.endswith(": test")]


def selected(directory, test):
    return directory.name == "studio-db" or "postgres_" in test


def main():
    failures, passed = [], 0
    for executable, directory, target in binaries():
        for test in ignored(executable):
            if not selected(directory, test):
                continue
            started = time.monotonic()
            result = subprocess.run(
                [executable, "--exact", test, "--ignored", "--test-threads=1"],
                cwd=directory,
                env={"RUST_MIN_STACK": STUDIO_THREAD_STACK, **os.environ,
                     "CARGO_MANIFEST_DIR": str(directory)},
                text=True, capture_output=True)
            outcome = "ok" if result.returncode == 0 else "FAILED"
            print(f"test {target}::{test} ... {outcome} ({time.monotonic() - started:.1f}s)",
                  flush=True)
            if result.returncode == 0:
                passed += 1
            else:
                failures.append(test)
                sys.stdout.write(result.stdout + result.stderr)
    print(f"database tests: {passed} passed; {len(failures)} failed")
    for test in failures:
        print(f"  failed: {test}")
    sys.exit(1 if failures else 0)


if __name__ == "__main__":
    main()
