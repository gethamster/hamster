-- One desired check per submission. Running work is kept separately so a later
-- head never changes what a running check is allowed to report.
CREATE TABLE verdict_refresh_jobs (
    submission_id UUID PRIMARY KEY REFERENCES source_submissions(id) ON DELETE CASCADE,
    desired_head TEXT NOT NULL,
    freeze_id TEXT NOT NULL,
    running_head TEXT,
    running_freeze_id TEXT,
    running_attempt UUID,
    running_binding UUID,
    failure TEXT,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CHECK ((running_head IS NULL) = (running_freeze_id IS NULL)),
    CHECK ((running_head IS NULL) = (running_attempt IS NULL)),
    CHECK ((running_head IS NULL) = (running_binding IS NULL))
);
