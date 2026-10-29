# Studio
Own the human workspace, Google authentication, PostgreSQL state and Casbin authorization. The harness (Adam) runs agent sessions inside sandboxes and keeps no server database; Studio owns durable state; Horde, Releases and Signals own their domains. Use existing React components and quiet-product-ui. Never commit secrets or private runtime state. Use only Google Cloud CLI, explicit project/context; user performs expired login.

Andrew's task-specific instruction: prioritize real local smoke tests and browser end-to-end flows. Coverage expansion and exhaustive unit tests are deferred. Do not add simulated success or bypass authorization to make a smoke pass. Work in parallel with bounded file ownership. Do not revert others' work. Parent owns shared manifests, migration numbering, public contracts and assembly. Commit/PR after local behavior is proven.

## Database (ADR 0008)
- Studio is the only PostgreSQL schema owner. Migrations live in `server/crates/studio-db/migrations`; `0001_baseline.sql` is the frozen squash of the original chain.
- Merged migrations are immutable. Add `NNNN_snake_case.sql` numbered above everything on the base; never edit, rename or delete one. `scripts/migrations.py guard` enforces this in CI.
- Changes ship expand/contract: add the new shape, move code and backfill in batches, remove the old shape in a later release. Never both in one release.
- Avoid long locks: `CREATE INDEX CONCURRENTLY` in its own file starting with `-- no-transaction`; add constraints `NOT VALID`, then `VALIDATE` in a later migration. `studio_db::migrate` sets `lock_timeout`; Squawk lints new files.
- Regenerate the snapshot with `scripts/migrations.py snapshot --write` and commit `crates/studio-db/schema.sql` with every migration.
- Database tests use `studio_db::test_util::{isolated, TestSchema}`, never hand-rolled schemas. `scripts/check.sh --database` runs them against `TEST_DATABASE_URL` and an S3-compatible endpoint.
- Locally the server migrates on startup (`STUDIO_MIGRATE=auto`). Deployments run `studio migrate` as a separate step and start with `STUDIO_MIGRATE=verify`. A database from before the baseline must be reset: `studio db reset --confirm <database>` (loopback only).
- Conversation transcripts are Studio's: the server copies harness sessions into `conversation_events` continuously and before a workspace sleeps. `studio transcripts backfill` copies every live session once (run it where sandboxes predate this) and names conversations whose sandbox is already gone.
