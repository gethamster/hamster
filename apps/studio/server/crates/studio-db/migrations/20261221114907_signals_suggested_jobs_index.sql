-- no-transaction
CREATE INDEX CONCURRENTLY signals_discovery_jobs_suggested_recent
    ON signals_discovery_jobs (project_id, created_at DESC, id DESC)
    WHERE kind <> 'incident' AND state = 'suggested';
