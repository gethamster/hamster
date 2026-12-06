-- Compact, redacted structured failure records keyed by the user-visible error_id
-- emitted in "(Error <id>)" messages. Allows Chief and Signals callers to diagnose
-- failures within their existing organization/project read permissions without raw
-- host or log access.
CREATE TABLE IF NOT EXISTS studio_failure_records (
    error_id TEXT PRIMARY KEY CHECK (char_length(error_id) BETWEEN 1 AND 128),
    org_id UUID,
    project_id UUID,
    conversation_id UUID,
    thread_id UUID,
    error_code TEXT NOT NULL CHECK (char_length(error_code) BETWEEN 1 AND 128),
    component TEXT NOT NULL CHECK (char_length(component) BETWEEN 1 AND 64),
    sanitized_reason TEXT NOT NULL CHECK (char_length(sanitized_reason) BETWEEN 1 AND 512),
    release_sha TEXT CHECK (release_sha IS NULL OR char_length(release_sha) BETWEEN 1 AND 128),
    version TEXT NOT NULL CHECK (char_length(version) BETWEEN 1 AND 64),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS studio_failure_records_created_at_idx
    ON studio_failure_records (created_at DESC);
