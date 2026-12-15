-- Record when an adopted external pull request was closed without merging, so thread
-- attention and lists stop showing it as pending without ever completing the thread,
-- and index webhook lookups by (provider, external_repository_id, external_change_id).
--
-- Locks: adding a nullable column without a default is metadata-only in PostgreSQL 17.
-- thread_external_changes is newly introduced and small; building the index inside the
-- migration transaction avoids leaving an invalid concurrent index under studio_db::migrate's
-- 10 s session lock_timeout.
ALTER TABLE thread_external_changes
    ADD COLUMN IF NOT EXISTS closed_at timestamptz;

-- squawk-ignore require-concurrent-index-creation
CREATE INDEX IF NOT EXISTS thread_external_changes_external
    ON thread_external_changes (provider, external_repository_id, external_change_id);
