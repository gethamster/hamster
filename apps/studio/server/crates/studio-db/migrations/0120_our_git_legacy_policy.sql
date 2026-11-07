-- Superseded by 0121's `policy_checked_at`; nothing reads this column, and a later
-- release drops it. It first shipped with an UPDATE marking every repository Studio
-- had created, a backfill that does not belong in a migration. This revision keeps
-- only the column. Every database has the same schema; only the column's data
-- differs: one that applied the shipped file keeps its marks, unused
-- (migration_revisions.csv keeps its receipt).
ALTER TABLE our_git_repositories
    ADD COLUMN legacy_policy boolean NOT NULL DEFAULT false;
