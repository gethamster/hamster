-- An incident keeps its analysis outcome after its thread is recorded. Earlier jobs
-- have no recorded outcome.
ALTER TABLE signals_discovery_jobs ADD COLUMN analysis_outcome text
    CONSTRAINT signals_discovery_jobs_analysis_outcome_check
    CHECK (analysis_outcome IN ('suggested', 'insufficient_evidence', 'failed'));

-- Incidents of one Signals issue can share a thread. Other suggestions stay one per thread.
ALTER TABLE signals_discovery_jobs DROP CONSTRAINT signals_discovery_jobs_thread_id_key;
-- The jobs table is small, so the index scan under the write lock is short.
-- squawk-ignore require-concurrent-index-creation
CREATE UNIQUE INDEX signals_discovery_jobs_suggested_thread
    ON signals_discovery_jobs (thread_id) WHERE kind <> 'incident';

-- Keep the thread lookup available for incident reads and the foreign key's ON DELETE action.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX signals_discovery_jobs_thread
    ON signals_discovery_jobs (thread_id) WHERE thread_id IS NOT NULL;
