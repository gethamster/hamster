#!/usr/bin/env python3
"""Studio migration checks (ADR 0008).

new       Creates migrations/<UTC YYYYMMDDHHMMSS>_<name>.sql, the name every new migration uses.
guard     New migrations carry a UTC timestamp version, no two files share a version, and new
          migrations pass Squawk. A timestamp older than the newest migration on the base is a
          warning (a branch merged late). Historical source revisions require exact checksum
          mappings. The existing four-digit migrations keep their hand-picked numbers.
          New migrations must also be rollback-safe: an older Studio keeps working over them
          (studio_rollback, the release build's own rules). The release build refuses every
          migration those rules refuse, on every target, so the guard has no marker to pass one.
snapshot  Applies every migration to a scratch database and compares the schema dump with
          the committed crates/studio-db/schema.sql (--write regenerates it).
"""

import argparse
import csv
import difflib
import hashlib
import os
import re
import subprocess
import sys
import urllib.parse
import uuid
from datetime import datetime, timedelta, timezone
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import studio_rollback  # noqa: E402

ROOT = Path(__file__).resolve().parents[1] / "server"
MIGRATIONS = ROOT / "crates/studio-db/migrations"
LEGACY_MIGRATIONS = ROOT / "crates/studio-db/legacy_migrations"
HOSTED_MIGRATIONS = ROOT / "crates/studio-db/hosted_migrations"
REVISIONS = ROOT / "crates/studio-db/migration_revisions.csv"
SNAPSHOT = ROOT / "crates/studio-db/schema.sql"
# The four-digit migrations were numbered by hand; every new one is named by its UTC creation
# time, so two open changes cannot take the same version. Both forms are sqlx i64 versions,
# and every timestamp sorts after every four-digit number.
NAME = re.compile(r"^(\d{4}|\d{14})_[a-z0-9_]+\.sql$")
SLUG = re.compile(r"^[a-z][a-z0-9_]*$")
TIMESTAMP = "%Y%m%d%H%M%S"
# A version this far ahead of the clock is a typo, and would make every later migration look late.
FUTURE_SLACK = timedelta(days=1)
BASELINE_VERSION = 1
# Studio migrations run in a transaction under a session lock_timeout (studio_db::migrate);
# re-runnability comes from sqlx recording each migration atomically.
SQUAWK_EXCLUDE = "prefer-robust-stmts,require-lock-timeout,require-statement-timeout"
# Merged migrations moved to a new number before any installation applied them, as
# {old name: new name}. The guard accepts the old name's removal only while the new file
# holds exactly the old bytes. Two changes merged 0232 twice on 2026-12-01; no installation
# had applied either (Foundry and every hosted tenant stopped at 0231), so the later one moved.
RENUMBERED = {
    "0232_optimize_chief_callbacks_and_polling_indexes.sql": "0233_optimize_chief_callbacks_and_polling_indexes.sql",
}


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


def version(name):
    """The sqlx version of a migration file name, or None when the name is malformed."""
    match = NAME.match(name)
    return int(match[1]) if match else None


def timestamped(name):
    match = NAME.match(name)
    return bool(match) and len(match[1]) == 14


def timestamp_problem(name, now):
    try:
        created = datetime.strptime(NAME.match(name)[1], TIMESTAMP).replace(tzinfo=timezone.utc)
    except ValueError:
        return f"{name} has a version that is not a UTC date and time; create it with migrations.py new"
    if created > now + FUTURE_SLACK:
        return f"{name} has a version in the future; create it with migrations.py new"
    return None


def problems_for(current, changes, merged, revisions=(), timestamps=False, now=None):
    """Rule check over file names: `changes` maps name -> git status since the base,
    `merged` lists versions already on the base. With `timestamps`, new files must carry a
    UTC timestamp version; otherwise (the frozen legacy and hosted histories) they are
    numbered above the base."""
    problems, versions = [], {}
    for name in current:
        if version(name) is None:
            form = "YYYYMMDDHHMMSS_snake_case.sql" if timestamps else "NNNN_snake_case.sql"
            problems.append(f"{name} must be named {form}")
            continue
        versions.setdefault(version(name), []).append(name)
    problems += [f"version {v:04} is used by {', '.join(n)}; give the newer file a new name with migrations.py new"
                 for v, n in versions.items() if len(n) > 1]
    added = [name for name, status in changes.items() if status == "A"]
    problems += [f"{name} is merged and frozen (status {status}); add a verified revision or a new migration"
                 for name, status in changes.items() if status != "A" and name not in revisions]
    if timestamps:
        now = now or datetime.now(timezone.utc)
        problems += [f"{n} is numbered by hand; new migrations are named by time, create it with migrations.py new"
                     for n in added if NAME.match(n) and not timestamped(n)]
        problems += [p for p in (timestamp_problem(n, now) for n in added if timestamped(n)) if p]
    elif merged:
        ceiling = max(merged)
        problems += [f"{n} must be numbered above {ceiling:04} on the base"
                     for n in added if version(n) is not None and version(n) <= ceiling]
    return problems, added


def late_warnings(added, merged):
    """New timestamped migrations older than the newest on the base: a branch merged late."""
    warnings = []
    for name in added:
        if not timestamped(name):
            continue
        newer = sorted(v for v in merged if v > version(name))
        if newer:
            warnings.append(
                f"{name} is older than {len(newer)} migration(s) already on the base, newest {newer[-1]}. "
                "Databases that applied those apply this one after them, and fresh databases apply it "
                "before them. Check it does not depend on or conflict with them, and that schema.sql "
                "still matches. To run it last everywhere, give it a new name with migrations.py new "
                "and move its SQL there.")
    return warnings


def git_changes(base, relative):
    """Changes since the merge base, including uncommitted and untracked files."""
    fork = git("merge-base", base, "HEAD").strip()
    changes = {}
    for line in git("diff", "--name-status", "--no-renames", fork, "--", ":(top)" + str(relative)).splitlines():
        status, path = line.split("\t", 1)
        changes[Path(path).name] = status
    for path in git("ls-files", "--others", "--exclude-standard", "--", ":(top)" + str(relative)).splitlines():
        changes[Path(path).name] = "A"
    return changes, versions_at(fork, relative)


def versions_at(ref, relative):
    """Migration versions in `relative` at `ref`."""
    return [v for v in (version(Path(p).name)
                        for p in git("ls-tree", "--full-tree", "--name-only", ref, str(relative) + "/").splitlines())
            if v is not None]


def verified_rewrites(base, directory, changes):
    """Accept only exact previous/current source pairs recorded for this history."""
    fork = git("merge-base", base, "HEAD").strip()
    repository = Path(git("rev-parse", "--show-toplevel").strip())
    with REVISIONS.open() as source:
        revisions = list(csv.DictReader(source))
    accepted = set()
    for name, status in changes.items():
        if status != "M":
            continue
        path = directory / name
        key = path.relative_to(REVISIONS.parent).as_posix()
        previous = subprocess.run(["git", "-C", str(repository), "show", f"{fork}:{path.relative_to(repository).as_posix()}"],
                                  check=True, capture_output=True).stdout
        old_hash, new_hash = hashlib.sha384(previous).hexdigest(), hashlib.sha384(path.read_bytes()).hexdigest()
        if any(row["path"] == key and row["previous_sha384"] == old_hash
               and row["current_sha384"] == new_hash for row in revisions):
            accepted.add(name)
    return accepted


def renumbered(base, relative, changes):
    """Old names in RENUMBERED whose removal is a pure move to their new number."""
    fork = git("merge-base", base, "HEAD").strip()
    accepted = set()
    for old, new in RENUMBERED.items():
        if changes.get(old) != "D" or not (MIGRATIONS / new).exists():
            continue
        previous = git("show", f"{fork}:{relative.as_posix()}/{old}")
        if (MIGRATIONS / new).read_text() == previous:
            accepted.add(old)
    return accepted


# Merged migrations the release rules refuse, kept because installations already applied
# them. Merged migrations are frozen and the guard checks only added ones, so this list
# matters only to the committed-history test. Never add a new migration here: the release
# build refuses it on every target whatever this list says. 20261208001418 merged with a
# '-- not rollback-safe' marker the guard then accepted, and held Studio publication.
ROLLBACK_EXEMPT = frozenset({
    "20261208001418_ask_cancel_keys_per_ask.sql",
})

HOW_TO_FIX = ("use additive DDL only (CREATE TABLE or INDEX, ADD COLUMN nullable or with a DEFAULT, "
              "ALTER TYPE ADD VALUE, a widened CHECK); do data backfills in idempotent application code, "
              "not in the migration; put drops, renames and NOT NULL in a later release, after no "
              "running Studio reads the old shape")


def rollback_problems(added, history):
    """Problems for added migrations {name: sql} that an older Studio cannot run over.

    The rules are the release build's (studio_rollback), but the history differs: the release
    build compares against the previously published Studio, this guard against the merge base.
    A widened check on a constraint that is not yet published can pass here and still be refused
    at publication. `history` is the base's migration statements in order, which a widened
    check is compared against.
    """
    problems = []
    for name, sql in sorted(added.items()):
        if name in ROLLBACK_EXEMPT:
            continue
        for reason in studio_rollback.unsafe_statements(studio_rollback.statements(sql), history):
            problems.append(f"{name} is not rollback-safe, {reason}")
    if problems:
        problems.append("the release build refuses these migrations on every target, and a "
                        f"'-- not rollback-safe' comment does not change that. To fix them, {HOW_TO_FIX}")
    return problems


def history_at(ref, relative):
    """Statements of every migration at `ref`, in version order."""
    names = sorted(Path(p).name for p in git("ls-tree", "--full-tree", "--name-only", ref, str(relative) + "/").splitlines()
                   if p.endswith(".sql"))
    return [statement for name in names
            for statement in studio_rollback.statements(git("show", f"{ref}:{relative}/{name}"))]


def guard(args):
    current = sorted(path.name for path in MIGRATIONS.glob("*.sql"))
    relative = MIGRATIONS.relative_to(Path(git("rev-parse", "--show-toplevel").strip()))
    changes, merged = git_changes(args.base, relative)
    moved = renumbered(args.base, relative, changes)
    changes = {name: status for name, status in changes.items() if name not in moved}
    problems, added = problems_for(current, changes, merged, verified_rewrites(args.base, MIGRATIONS, changes),
                                   timestamps=True)
    # The base tip, not only the fork point: main may have moved past this branch's migration.
    warnings = late_warnings(added, sorted(set(merged) | set(versions_at(args.base, relative))))
    legacy = sorted(path.name for path in LEGACY_MIGRATIONS.glob("*.sql"))
    legacy_relative = LEGACY_MIGRATIONS.relative_to(Path(git("rev-parse", "--show-toplevel").strip()))
    legacy_changes, legacy_merged = git_changes(args.base, legacy_relative)
    # README is documentation, not a migration.
    legacy_changes = {n: s for n, s in legacy_changes.items() if n.endswith('.sql')}
    legacy_problems, legacy_added = problems_for(legacy, legacy_changes, legacy_merged,
                                               verified_rewrites(args.base, LEGACY_MIGRATIONS, legacy_changes))
    problems += ["legacy history: " + p for p in legacy_problems]
    hosted = sorted(path.name for path in HOSTED_MIGRATIONS.glob("*.sql"))
    hosted_relative = HOSTED_MIGRATIONS.relative_to(Path(git("rev-parse", "--show-toplevel").strip()))
    hosted_changes, hosted_merged = git_changes(args.base, hosted_relative)
    hosted_changes = {n: s for n, s in hosted_changes.items() if n.endswith('.sql')}
    hosted_problems, hosted_added = problems_for(hosted, hosted_changes, hosted_merged,
                                               verified_rewrites(args.base, HOSTED_MIGRATIONS, hosted_changes))
    problems += ["hosted history: " + p for p in hosted_problems]
    if legacy_merged:
        problems += [f"{n} must be numbered above historical version {max(legacy_merged):04}"
                     for n in added if version(n) is not None and version(n) <= max(legacy_merged)]
    if hosted_merged:
        problems += [f"{n} must be numbered above hosted version {max(hosted_merged):04}"
                     for n in added if version(n) is not None and version(n) <= max(hosted_merged)]
    fresh = {n: (MIGRATIONS / n).read_text() for n in added if timestamped(n) and (MIGRATIONS / n).exists()}
    if fresh:
        problems += rollback_problems(fresh, history_at(git("merge-base", args.base, "HEAD").strip(), relative))
    lintable = [MIGRATIONS / n for n in added if version(n) is not None and version(n) != BASELINE_VERSION]
    # The legacy history mirrors the early numbered migrations 45 versions higher.
    mirrored = {f"{version(n) + 45:04}" + n[4:] for n in current
                if version(n) is not None and not timestamped(n) and version(n) > 1}
    lintable += [LEGACY_MIGRATIONS / n for n in legacy_added
                 if version(n) is not None and version(n) > 45 and n not in mirrored]
    lintable += [HOSTED_MIGRATIONS / n for n in hosted_added if version(n) is not None]
    if args.squawk and lintable:
        for path in lintable:
            mode = "--no-assume-in-transaction" if no_transaction(path) else "--assume-in-transaction"
            result = subprocess.run([args.squawk, mode, "--pg-version=17.0", f"--exclude={SQUAWK_EXCLUDE}",
                                     str(path)], text=True)
            if result.returncode:
                problems.append(f"{path.name} fails Squawk")
    elif lintable:
        print(f"migration check: Squawk not run on {', '.join(p.name for p in lintable)} (pass --squawk)", file=sys.stderr)
    for warning in warnings:
        print(f"migration check: warning: {warning}", file=sys.stderr)
    if problems:
        fail(problems)
    print(f"migration check: {len(current)} fresh, {len(legacy)} legacy and {len(hosted)} hosted migrations, guard passed")


def ordered(directory):
    """Migration files in sqlx order: by version, not by name."""
    return sorted(directory.glob("*.sql"), key=lambda path: (version(path.name) or 0, path.name))


def create(args, now=None):
    """Writes an empty migration named by the current UTC time and prints its path."""
    slug = args.name.strip().lower().replace("-", "_").replace(" ", "_")
    if not SLUG.match(slug):
        fail([f"{args.name!r} is not a usable name; use letters, digits and underscores, starting with a letter"])
    stamp = (now or datetime.now(timezone.utc)).strftime(TIMESTAMP)
    taken = [path.name for path in MIGRATIONS.glob(f"{stamp}_*.sql")]
    if taken:
        fail([f"version {stamp} is already used by {', '.join(taken)}; run the command again in a second"])
    path = MIGRATIONS / f"{stamp}_{slug}.sql"
    path.write_text(f"-- {slug.replace('_', ' ').capitalize()}.\n")
    print(path)
    return path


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
        for path in ordered(MIGRATIONS):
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
    n = sub.add_parser("new", help="create a migration named by the current UTC time")
    n.add_argument("name", help="what the migration does, in snake_case")
    g = sub.add_parser("guard")
    g.add_argument("--base", default="origin/main", help="ref the branch merges into")
    g.add_argument("--squawk", help="path to a pinned squawk binary")
    s = sub.add_parser("snapshot")
    s.add_argument("--admin-url", help="server URL allowed to create scratch databases")
    s.add_argument("--bin-dir", help="directory holding psql and pg_dump 17")
    s.add_argument("--write", action="store_true", help="regenerate schema.sql")
    args = parser.parse_args()
    {"new": create, "guard": guard, "snapshot": snapshot}[args.command](args)


if __name__ == "__main__":
    main()
