"""Verify reviewed import inventories without requiring the superseded checkouts."""
from pathlib import Path
import hashlib
import json

ROOT = Path(__file__).resolve().parent.parent
for app in ("studio", "agent"):
    root = ROOT / "apps" / app
    manifest = json.loads((root / "source-import.json").read_text())
    records = manifest["files"]
    if isinstance(records, list):
        expected = {item["path"]: item["importedSha256"] for item in records}
    else:
        expected = dict(records)
        for name, change in manifest["transformations"].items():
            expected[name] = change["currentSha256"]
    for name, digest in expected.items():
        path = root / name
        assert path.is_file(), f"Missing imported source: {app}/{name}"
        assert hashlib.sha256(path.read_bytes()).hexdigest() == digest, f"Unrecorded source change: {app}/{name}"
    print(f"{app}: verified {len(expected)} imported files")
