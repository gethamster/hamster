---
name: pre-pr
description: >-
  Use before opening or updating a pull request in this repository, and before
  pushing a branch meant for one. Check the branch against the latest main,
  keep Studio schema changes to at most one migration per pull request, run the
  format checks for Rust changes, and select migration checks only for SQL
  changes, reusing existing verification.
metadata:
  audience: "contributors"
---

# Pre-PR

Run this immediately before pushing a review branch or creating/updating a
Source review in Foundry. `origin` is the canonical Foundry remote; GitHub remains
a supported customer source provider, not the upstream for these repositories. It adds no review round; it catches mistakes that are expensive after
merge.

## 1. Rebase on the latest main

`git fetch origin main` and confirm `git merge-base --is-ancestor origin/main HEAD`.
If main moved, rebase, re-sign and rerun the affected checks below. Do not rely
on an earlier fetch.

## 2. One migration per pull request

A pull request adds at most **one** file under
`apps/studio/server/crates/studio-db/migrations/`:

```sh
git diff --name-only --diff-filter=A origin/main...HEAD -- \
  apps/studio/server/crates/studio-db/migrations | wc -l   # must be 0 or 1
```

- Never split one change into an "add" and a "validate" migration. If Squawk
  requires a separate `VALIDATE CONSTRAINT`, either add the constraint
  `NOT VALID` only (when existing rows are known to satisfy it, say so in the
  migration comment) or ship the validation in a later, separate pull request.
- If a change truly needs two schema steps, split the pull request.
- Create it with `python3 -I apps/studio/scripts/migrations.py new <snake_case_name>`.
  It is named by the current UTC time (`YYYYMMDDHHMMSS_<name>.sql`), so it never
  takes another branch's version. Do not pick a four-digit number: the guard
  refuses new hand-numbered files.
- If the guard warns that your migration is older than one already on main
  (your branch merged late), check that it does not depend on or conflict with
  the newer ones. To make it run last everywhere, create a new file with the
  helper, move your SQL into it and delete the old one (it is not merged yet).
- Edit only your own unmerged migration; never change a merged one.

## 3. Migration checks for SQL changes

When the pull request changes Studio migration SQL, verify it with the existing
migration guard and schema snapshot checks. Reuse applicable current-head CI
evidence; opening or updating a pull request does not require repeating it locally.
When local verification is needed, use isolated PostgreSQL 17
(`TEST_DATABASE_URL`) and squawk-cli 2.61.0:

```sh
python3 -I apps/studio/scripts/migrations.py snapshot --write   # update schema.sql if changed
python3 -I apps/studio/scripts/migrations.py guard --base origin/main --squawk "$(command -v squawk)"
```

Both must pass for the SQL change. Commit `schema.sql` only if the schema changes.
Changes without migration SQL do not require these commands or a schema rewrite.
`migrations.py guard` also enforces rollback safety: new migrations must be additive-only
(or widen an existing `CHECK (col IN (...))` constraint to a superset; `DROP INDEX` and
other destructive statements fail). No comment or marker passes a non-additive migration:
the release build refuses it on every target. Backfill data in idempotent application code,
and drop or rename in a later release, after no running Studio reads the old shape.

## 4. Format checks for Rust changes

When the pull request changes Rust code in Studio or the agent, run the format check
of each part it touches. Neither needs a build:

```sh
cargo fmt --manifest-path apps/studio/server/Cargo.toml --all --check
cargo fmt --manifest-path apps/agent/Cargo.toml --all --check
```

Both must pass; nothing checks formatting after this step. To repair a failure, run the
same command without `--check`, not by hand. Main passes both, so a reported file comes
from your branch. Studio is built with Rust 1.98.1; stable Rust 1.96 to 1.100 gives the
same result. Changes without Rust code do not require these commands.

## 5. Affected checks

Select the affected behavior's existing checks from the root `AGENTS.md` and
the current Dagger verification recipe,
following shared verified-delivery guidance. Use
`apps/studio/scripts/check.sh --database` when database behavior needs verification,
reusing valid results.
Do not provision PostgreSQL or S3 for an unrelated change. Record any failure
that also occurs on main as pre-existing instead of hiding it.
