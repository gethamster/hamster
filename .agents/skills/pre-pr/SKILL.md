---
name: pre-pr
description: >-
  Use before opening or updating a pull request in this repository, and before
  pushing a branch meant for one. Check the branch against the latest main,
  keep Studio schema changes to exactly one migration per pull request, and run
  the migration guard, schema snapshot and affected checks.
metadata:
  audience: "contributors"
---

# Pre-PR

Run this immediately before `gh pr create` or a push that updates a pull
request. It adds no review round; it catches mistakes that are expensive after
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
- Number it one above the highest migration on the latest main. Check open
  pull requests and other active worktrees for the same number
  (`gh pr list --state open --json number,files`, `git -C <worktree> status`) and
  renumber before opening if another branch already claims it.
- Edit only your own unmerged migration; never change a merged one.

## 3. Migration gates

With an isolated scratch PostgreSQL 17 (`TEST_DATABASE_URL`) and squawk-cli 2.61.0:

```sh
python3 -I apps/studio/scripts/migrations.py snapshot --write   # commit schema.sql
python3 -I apps/studio/scripts/migrations.py guard --base origin/main --squawk "$(command -v squawk)"
```

Both must pass, and `schema.sql` must be committed in the same pull request.

## 4. Affected checks

Run the changed components' existing checks (see the root `AGENTS.md`), for a
Studio schema or server change at least `apps/studio/scripts/check.sh --database`
against isolated PostgreSQL and S3. Record any failure that also occurs on main
as pre-existing instead of hiding it.
