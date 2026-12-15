-- Repository rules belong to the project so a disconnected selection can pause.
ALTER TABLE projects ADD COLUMN github_intake jsonb NOT NULL DEFAULT '{}';

ALTER TABLE signals_discovery_jobs DROP CONSTRAINT signals_discovery_jobs_kind_check;
ALTER TABLE signals_discovery_jobs ADD CONSTRAINT signals_discovery_jobs_kind_check
    CHECK (kind IN ('incident', 'feedback', 'trace', 'metric', 'github')) NOT VALID;

-- Keep the existing one-suggestion-per-thread index intact. Several GitHub
-- deliveries may point to the same Thread, including one with a Change.
ALTER TABLE signals_discovery_jobs ADD COLUMN github_thread_id uuid
    REFERENCES workspace_threads(id) ON DELETE SET NULL;
ALTER TABLE signals_discovery_jobs ADD COLUMN github_repository_id bigint;
ALTER TABLE signals_discovery_jobs ADD COLUMN github_subject text;

-- Both indexes start empty. The first also bounds the per-repository burst query.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX signals_discovery_github_repo
    ON signals_discovery_jobs (project_id, github_repository_id, created_at DESC)
    WHERE kind='github';
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX signals_discovery_github_subject
    ON signals_discovery_jobs (project_id, github_repository_id, github_subject, created_at DESC)
    WHERE kind='github';
