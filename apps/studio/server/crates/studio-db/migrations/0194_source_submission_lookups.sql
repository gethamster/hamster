-- Lookups on source_submissions, which had only its primary key and the open-branch index.
-- The table holds one row per accepted or raised change, so each build holds its writes once,
-- briefly, in the migration.

-- Whether a submission names a kept patch or merge check: the hourly cleanup and the deletion
-- of a replaced head's rows (`source_change_patches`, `source_change_landings`).
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX source_submissions_head_idx ON source_submissions (repository_id, head_sha);

-- A thread's latest submission in a repository, which the Source worker reads for each thread
-- it brings up to date, and the changes raised on a thread.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX source_submissions_thread_idx ON source_submissions (thread_id, repository_id, created_at);

-- The Releases list: a project's submissions, most recently updated first.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX source_submissions_project_idx ON source_submissions (project_id, updated_at);
