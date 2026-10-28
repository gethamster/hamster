"""Guard the actual hosted native build graph without hiding lockfile advisories."""
import hashlib
import json
from pathlib import Path
import re
import subprocess
import unittest

ROOT = Path(__file__).resolve().parents[1]


def selected_packages(target):
    command = ["cargo", "tree", "--manifest-path", str(ROOT / "Cargo.toml"),
               "--locked", "--target", target,
               "--edges", "normal,build,dev", "--prefix", "none", "--format", "{p}"]
    output = subprocess.check_output(command, text=True)
    return sorted({match.groups() for line in output.splitlines()
                   if (match := re.match(r"^([A-Za-z0-9_-]+) v([^ ]+)", line))})


class DependencySecurity(unittest.TestCase):
    def test_record_binds_the_current_manifest_and_lock(self):
        record = json.loads((ROOT / "vendor/active-dependencies.json").read_text())
        for filename, key in [("Cargo.toml", "manifest_sha256"), ("Cargo.lock", "lock_sha256")]:
            self.assertEqual(record[key], hashlib.sha256((ROOT / filename).read_bytes()).hexdigest())

    def test_hosted_targets_exclude_rsa_and_use_the_fixed_xml_parser(self):
        for target in ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"]:
            with self.subTest(target=target):
                packages = selected_packages(target)
                names = {name for name, _ in packages}
                self.assertFalse(names & {"rsa", "openidconnect", "sqlx-mysql"})
                self.assertEqual({version for name, version in packages if name == "quick-xml"},
                                 {"0.42.0"})


if __name__ == "__main__":
    unittest.main()
