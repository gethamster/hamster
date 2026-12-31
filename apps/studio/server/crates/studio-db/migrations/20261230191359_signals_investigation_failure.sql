-- Why an analysis failed, and when it ended. Earlier jobs have neither.
-- No list of codes: the agent adds codes in its own releases, and readers show a general
-- sentence for one they do not know. The length check reads this small table once.
ALTER TABLE signals_discovery_jobs ADD COLUMN analysis_failure_code text
    CONSTRAINT signals_discovery_jobs_analysis_failure_code_check
    CHECK (char_length(analysis_failure_code) BETWEEN 1 AND 128);
ALTER TABLE signals_discovery_jobs ADD COLUMN analysis_finished_at timestamptz;
