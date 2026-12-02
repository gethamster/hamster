-- Wave 1 Our Git export improvements:
-- 1. Persist sanitized, actionable error diagnostics on export targets and mirrored pulls.
-- 2. Track local-session raised changes (source_branch) alongside delivery sandbox changes
--    (source_branch = '') in source_export_pulls, plus the exact remote_branch Hamster pushed
--    so it can safely clean up only its own mirrored branches after merge or rejection.

ALTER TABLE source_export_targets
    ADD COLUMN last_error TEXT;

ALTER TABLE source_export_pulls
    ADD COLUMN source_branch TEXT NOT NULL DEFAULT '',
    ADD COLUMN remote_branch TEXT,
    ADD COLUMN last_error TEXT;

-- Replace the primary key from (repository_id, thread_id) to
-- (repository_id, thread_id, source_branch) so multiple local-session changes
-- on the same thread each get their own mirrored pull request.
-- source_export_pulls holds one row per mirrored pull request and is small.
-- squawk-ignore require-concurrent-index-creation
CREATE UNIQUE INDEX source_export_pulls_repo_thread_branch_idx
    ON source_export_pulls (repository_id, thread_id, source_branch);

ALTER TABLE source_export_pulls
    DROP CONSTRAINT source_export_pulls_pkey,
    ADD CONSTRAINT source_export_pulls_pkey
        PRIMARY KEY USING INDEX source_export_pulls_repo_thread_branch_idx;
