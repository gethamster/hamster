-- no-transaction
-- Drop an invalid index left by a failed concurrent build before retrying.
CREATE INDEX CONCURRENTLY IF NOT EXISTS signals_discovery_jobs_suggested_recent
    ON signals_discovery_jobs (project_id, created_at DESC, id DESC)
    WHERE kind <> 'incident' AND state = 'suggested';
