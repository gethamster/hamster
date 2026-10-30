#!/usr/bin/env python3
"""Studio migration checks (ADR 0008).

guard     Merged migrations are immutable; new ones are named NNNN_snake.sql, numbered
          above everything on the base ref and pass Squawk.
snapshot  Applies every migration to a scratch database and compares the schema dump with
          the committed crates/studio-db/schema.sql (--write regenerates it).
"""

import argparse
import difflib
import os
import re
import subprocess
import sys
import urllib.parse
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1] / "server"
MIGRATIONS = ROOT / "crates/studio-db/migrations"
LEGACY_MIGRATIONS = ROOT / "crates/studio-db/legacy_migrations"
SNAPSHOT = ROOT / "crates/studio-db/schema.sql"
NAME = re.compile(r"^(\d{4})_[a-z0-9_]+\.sql$")
BASELINE_VERSION = 1
# Studio migrations run in a transaction under a session lock_timeout (studio_db::migrate);
# re-runnability comes from sqlx recording each migration atomically.
SQUAWK_EXCLUDE = "prefer-robust-stmts,require-lock-timeout,require-statement-timeout"


def run(*args, capture=True, **kwargs):
    return subprocess.run(args, check=True, text=True, capture_output=capture, **kwargs).stdout


def fail(problems):
    for problem in problems:
        print(f"migration check: {problem}", file=sys.stderr)
    sys.exit(1)


def git(*args):
    # Pathspecs below are relative to the repository root.
    return run("git", "-C", str(ROOT), "-c", "core.quotepath=off", *args)


def no_transaction(path):
    with path.open() as handle:
        return handle.readline().strip() == "-- no-transaction"


def problems_for(current, changes, merged):
    """Rule check over file names: `changes` maps name -> git status since the base,
    `merged` lists versions already on the base."""
    problems, versions = [], {}
    for name in current:
        match = NAME.match(name)
        if not match:
            problems.append(f"{name} must be named NNNN_snake_case.sql")
            continue
        versions.setdefault(int(match[1]), []).append(name)
    problems += [f"version {v:04} is used by {', '.join(n)}" for v, n in versions.items() if len(n) > 1]
    added = [name for name, status in changes.items() if status == "A"]
    problems += [f"{name} is merged and frozen (status {status}); add a new migration instead"
                 for name, status in changes.items() if status != "A"]
    if merged:
        ceiling = max(merged)
        problems += [f"{n} must be numbered above {ceiling:04} on the base"
                     for n in added if NAME.match(n) and int(NAME.match(n)[1]) <= ceiling]
    return problems, added


def git_changes(base, relative):
    """Changes since the merge base, including uncommitted and untracked files."""
    fork = git("merge-base", base, "HEAD").strip()
    changes = {}
    for line in git("diff", "--name-status", "--no-renames", fork, "--", ":(top)" + str(relative)).splitlines():
        status, path = line.split("\t", 1)
        changes[Path(path).name] = status
    for path in git("ls-files", "--others", "--exclude-standard", "--", ":(top)" + str(relative)).splitlines():
        changes[Path(path).name] = "A"
    merged = [int(m[1]) for m in (NAME.match(Path(p).name)
                                  for p in git("ls-tree", "--full-tree", "--name-only", fork, str(relative) + "/").splitlines()) if m]
    return changes, merged


def guard(args):
    current = sorted(path.name for path in MIGRATIONS.glob("*.sql"))
    relative = MIGRATIONS.relative_to(Path(git("rev-parse", "--show-toplevel").strip()))
    changes, merged = git_changes(args.base, relative)
    problems, added = problems_for(current, changes, merged)
    legacy = sorted(path.name for path in LEGACY_MIGRATIONS.glob("*.sql"))
    legacy_relative = LEGACY_MIGRATIONS.relative_to(Path(git("rev-parse", "--show-toplevel").strip()))
    legacy_changes, legacy_merged = git_changes(args.base, legacy_relative)
    # README is documentation, not a migration.
    legacy_changes = {n: s for n, s in legacy_changes.items() if n.endswith('.sql')}
    legacy_problems, legacy_added = problems_for(legacy, legacy_changes, legacy_merged)
    problems += ["legacy history: " + p for p in legacy_problems]
    for name in current:
        version = int(name[:4]) if NAME.match(name) else 0
        if version > 1 and version != 4:
            counterpart = LEGACY_MIGRATIONS / (f"{version + 45:04}" + name[4:])
            if not counterpart.is_file() or counterpart.read_bytes() != (MIGRATIONS / name).read_bytes():
                problems.append(f"{name} must have an identical legacy-history migration at version {version + 45:04}")
    lintable = [MIGRATIONS / n for n in added if NAME.match(n) and int(NAME.match(n)[1]) != BASELINE_VERSION]
    mirrored = {f"{int(n[:4]) + 45:04}" + n[4:] for n in current if NAME.match(n) and int(n[:4]) > 1}
    lintable += [LEGACY_MIGRATIONS / n for n in legacy_added
                 if NAME.match(n) and int(n[:4]) > 45 and n not in mirrored]
    if args.squawk and lintable:
        for path in lintable:
            mode = "--no-assume-in-transaction" if no_transaction(path) else "--assume-in-transaction"
            result = subprocess.run([args.squawk, mode, "--pg-version=17.0", f"--exclude={SQUAWK_EXCLUDE}",
                                     str(path)], text=True)
            if result.returncode:
                problems.append(f"{path.name} fails Squawk")
    elif lintable:
        print(f"migration check: Squawk not run on {', '.join(p.name for p in lintable)} (pass --squawk)", file=sys.stderr)
    if problems:
        fail(problems)
    print(f"migration check: {len(current)} fresh and {len(legacy)} legacy migrations, guard passed")


def database_url(admin_url, name):
    parts = urllib.parse.urlsplit(admin_url)
    return urllib.parse.urlunsplit(parts._replace(path="/" + name))


def normalize(dump):
    lines = [line for line in dump.splitlines()
             if not line.startswith("\\") and not line.startswith("-- Dumped ")]
    return re.sub(r"\n{3,}", "\n\n", "\n".join(lines)).strip() + "\n"


def schema_dump(admin_url, bin_dir):
    psql = str(Path(bin_dir) / "psql") if bin_dir else "psql"
    pg_dump = str(Path(bin_dir) / "pg_dump") if bin_dir else "pg_dump"
    name = "studio_snapshot_" + uuid.uuid4().hex[:12]
    run(psql, admin_url, "-v", "ON_ERROR_STOP=1", "-qc", f"CREATE DATABASE {name}")
    try:
        url = database_url(admin_url, name)
        for path in sorted(MIGRATIONS.glob("*.sql")):
            single = [] if no_transaction(path) else ["--single-transaction"]
            run(psql, url, "-v", "ON_ERROR_STOP=1", "-q", *single, "-f", str(path))
        return normalize(run(pg_dump, url, "--schema-only", "--no-owner", "--no-privileges",
                             "--no-comments"))
    finally:
        run(psql, admin_url, "-qc", f"DROP DATABASE IF EXISTS {name}")


def snapshot(args):
    admin_url = args.admin_url or os.environ.get("TEST_DATABASE_URL")
    if not admin_url:
        fail(["pass --admin-url or set TEST_DATABASE_URL"])
    dump = schema_dump(admin_url, args.bin_dir)
    if args.write:
        SNAPSHOT.write_text(dump)
        print(f"migration check: wrote {SNAPSHOT.relative_to(ROOT)}")
        return
    committed = SNAPSHOT.read_text() if SNAPSHOT.exists() else ""
    if committed != dump:
        sys.stdout.writelines(difflib.unified_diff(committed.splitlines(True), dump.splitlines(True),
                                                   "schema.sql (committed)", "schema.sql (migrated)"))
        fail(["schema.sql is stale; run apps/studio/scripts/migrations.py snapshot --write"])
    print("migration check: schema.sql matches the migrated schema")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="command", required=True)
    g = sub.add_parser("guard")
    g.add_argument("--base", default="origin/main", help="ref the branch merges into")
    g.add_argument("--squawk", help="path to a pinned squawk binary")
    s = sub.add_parser("snapshot")
    s.add_argument("--admin-url", help="server URL allowed to create scratch databases")
    s.add_argument("--bin-dir", help="directory holding psql and pg_dump 17")
    s.add_argument("--write", action="store_true", help="regenerate schema.sql")
    args = parser.parse_args()
    {"guard": guard, "snapshot": snapshot}[args.command](args)


if __name__ == "__main__":
    main()
