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
- Merged migrations are immutable. Add `NNNN_snake_case.sql` numbered above everything on the base; never edit, rename or delete one. `scripts/migrations.py guard` enforces this in CI.
- Changes ship expand/contract: add the new shape, move code and backfill in batches, remove the old shape in a later release. Never both in one release.
- Avoid long locks: `CREATE INDEX CONCURRENTLY` in its own file starting with `-- no-transaction`; add constraints `NOT VALID`, then `VALIDATE` in a later migration. `studio_db::migrate` sets `lock_timeout`; Squawk lints new files.
- Regenerate the snapshot with `scripts/migrations.py snapshot --write` and commit `server/crates/studio-db/schema.sql` with every migration.
- Database tests use `studio_db::test_util::{isolated, TestSchema}`, never hand-rolled schemas. `scripts/check.sh --database` runs them against `TEST_DATABASE_URL` and an S3-compatible endpoint.
- Locally the server migrates on startup (`STUDIO_MIGRATE=auto`). Deployments run `studio migrate` as a separate step and start with `STUDIO_MIGRATE=verify`. Existing released databases retain their original SQLx prefix through `server/crates/studio-db/legacy_migrations`, and existing hosted installations through `server/crates/studio-db/hosted_migrations`; the squash is for fresh installs. Keep all three prefixes immutable; append new migrations once in the common `migrations/` directory, numbered above every history (currently 0070). Never reset an existing installation to adopt the squash. Quiesce writers and retain a matching state/database recovery point before upgrades; see the `legacy_migrations` README for rollback requirements.
- Conversation transcripts are Studio's: the server copies harness sessions into `conversation_events` continuously and before a workspace sleeps. `studio transcripts backfill` copies every live session once (run it where sandboxes predate this) and names conversations whose sandbox is already gone.
- Recovery continuations from before migration 0117 name no recovery until `studio continuations backfill` links them (by their `replacement:<lost generation>:<sandbox>` key, one thread per transaction; safe to re-run and beside a live Studio). Run it on every installation after `studio migrate` reaches 0117, and again until it reports `held` 0 (`held` counts continuations a dispatch was sending, which the next run links; `unmatched` counts keys whose recovery was never recorded, which nothing links). Until it has run, an unsent pre-0117 continuation is neither superseded nor folded. Only after every installation reports `held` 0, in a later release: a migration that `VALIDATE`s `team_deliveries_recovery_fkey`, and `team.retry`'s copy stops carrying a System delivery's operation ID. Then delete the backfill.
