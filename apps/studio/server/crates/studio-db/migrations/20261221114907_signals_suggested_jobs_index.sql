-- squawk-ignore require-concurrent-index-creation
-- This partial index covers only suggested jobs; it is a small subset of the job table.
CREATE INDEX signals_discovery_jobs_suggested_recent
    ON signals_discovery_jobs (project_id, created_at DESC, id DESC)
    WHERE kind <> 'incident' AND state = 'suggested';
