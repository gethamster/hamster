# Studio

Follow the [root contributor instructions](../../AGENTS.md) and their shared
oss-delivery policy. These notes add ownership and database constraints, not
another contributor review, test suite, or approval round.

Studio owns the human workspace, Google authentication, PostgreSQL state, and
Casbin authorization. The Adam harness runs sessions inside sandboxes; Studio
owns durable state. System runs the native Discovery and Delivery roles through Adam and OpenShell; Releases and Signals retain their separate domains. The retained Run bridge remains a distinct integration contract.
Reuse existing React components and
[interface-design](../../.agents/skills/interface-design/SKILL.md).
New or edited user-facing copy in `apps/studio/web/src` uses the typographic ellipsis `…` and the curly apostrophe `’`. Code, comments, identifiers, string delimiters and server messages keep a straight `'`.
MCP Apps cards and their index have their own notes: [web/src/mcp-apps/AGENTS.md](web/src/mcp-apps/AGENTS.md).

Use relevant local smoke and browser flows for changed behavior. Do not expand
coverage or exhaustively retest unaffected states. Never simulate success or
bypass authorization to make a check pass. Delegate only when useful, with
bounded ownership; preserve other contributors' work. Coordinate shared manifests,
migration numbering, public contracts, and integration through their owner.
Keep secrets and private runtime state out of Git. Google Cloud uses CLI tools
with explicit project/context; the user performs expired authentication.

## Database (ADR 0008)
- Studio is the only PostgreSQL schema owner. Migrations live in `server/crates/studio-db/migrations`; `0001_baseline.sql` is the frozen squash of the original chain.
- Merged migrations are immutable. Add `NNNN_snake_case.sql` numbered above everything on the base; never edit, rename or delete one. The exception is a revision for a change no new migration can make (its SQL would fail on fresh installs, or produce schema or data that no new migration can correct) or for a terminology change, recorded as exact previous/current pairs in `server/crates/studio-db/migration_revisions.csv`, which keep the receipts of databases that already applied the file. Each revision needs one row per released receipt. Avoid rewording a shipped migration's comments otherwise: each edit adds a row and rewrites the current checksum on every row for that file. `scripts/migrations.py guard` checks each edited file's base→head pair; keeping a row for every older released receipt, and the reason for the revision, is on the author.
- Changes ship expand/contract: add the new shape, move code and backfill in batches, remove the old shape in a later release. Never both in one release.
- Avoid long locks: add constraints `NOT VALID`, then `VALIDATE` in a later migration. `studio_db::migrate` sets a `lock_timeout` (`MIGRATION_LOCK_TIMEOUT`); a transactional migration that hits it rolls back with nothing recorded, so `studio migrate` reruns cleanly. Build an index inside the transaction when a scan of the table is short, with `-- squawk-ignore require-concurrent-index-creation` and the reason. Reserve `CREATE INDEX CONCURRENTLY` (its own file, starting with `-- no-transaction`) for tables too large to scan under a write lock: a concurrent build that times out after it has started, typically while it waits for open transactions, leaves an invalid index that fails every later run until someone drops it by hand. Squawk lints new files.
- Regenerate the snapshot with `scripts/migrations.py snapshot --write` and commit `server/crates/studio-db/schema.sql` with every migration.
- Database tests use `studio_db::test_util::{isolated, TestSchema}`, never hand-rolled schemas. `scripts/check.sh --database` runs them against `TEST_DATABASE_URL` and an S3-compatible endpoint.
- Locally the server migrates on startup (`STUDIO_MIGRATE=auto`). Deployments run `studio migrate` as a separate step and start with `STUDIO_MIGRATE=verify`. Existing released databases retain their original SQLx prefix through `server/crates/studio-db/legacy_migrations`, and existing hosted installations through `server/crates/studio-db/hosted_migrations`; the squash is for fresh installs. Keep all three prefixes immutable; append new migrations once in the common `migrations/` directory, numbered above every history (currently 0070). Never reset an existing installation to adopt the squash. Quiesce writers and retain a matching state/database recovery point before upgrades; see the `legacy_migrations` README for rollback requirements.
- Conversation transcripts are Studio's: the server copies harness sessions into `conversation_events` continuously and before a workspace sleeps. `studio transcripts backfill` copies every live session once (run it where sandboxes predate this) and names conversations whose sandbox is already gone.
- Recovery continuations from before migration 0117 name no recovery until Studio links them: after it starts, `team_work::link_continuations` links them by their `replacement:<lost generation>:<sandbox>` key, one thread per transaction beside live work, retries any a dispatch was sending, and stops once none is left. Migration 0119's partial index keeps that check cheap on every later start. No operator step. Releases `releases/90519b87…`, `releases/56667f72…` and `releases/29e2f0ba…` shipped a `studio continuations backfill` command for this; later releases no longer have it, because Studio links them by itself, so drop it from any runbook. Keys whose recovery was never recorded are never linked and stay inert. In a later release, after this one has run everywhere, one migration `VALIDATE`s `team_deliveries_recovery_fkey` and drops `team_delivery_unlinked_continuation`, `team.retry`'s copy stops carrying a System delivery's operation ID, and the linking task is deleted. `VALIDATE` skips the NULLs an unlinked continuation has, so it would pass on an installation that skipped this release and leave its old continuations unlinked for good. That migration must therefore begin with this guard, so it refuses instead:
  ```sql
  DO $$
  BEGIN
    IF EXISTS (
      SELECT 1 FROM team_deliveries d
      WHERE d.recovery_generation IS NULL AND d.origin_actor_id IS NULL AND d.operation_id LIKE 'replacement:%'
        AND EXISTS (SELECT 1 FROM team_delivery_recoveries r WHERE r.thread_id=d.thread_id AND d.operation_id='replacement:'||r.lost_generation||':'||r.sandbox_id)
    ) THEN
      RAISE EXCEPTION 'Recovery continuations from before migration 0117 are not linked. Start the previous Studio release until it logs them linked, then migrate again.';
    END IF;
  END $$;
  ```
- Our Git repositories Studio created before migration 0121 are checked after Studio starts: `source::converge_policies` replaces the base-branch rule creation set before `system-source-no-delete` existed, then sets `our_git_repositories.policy_checked_at`, as creation does for every later repository. No operator step. `releases/9cb313c0…` shipped 0120 with an UPDATE marking those repositories in `legacy_policy`; 0120 is now schema-only (a recorded revision) and nothing reads that column. A later release drops `legacy_policy`.
