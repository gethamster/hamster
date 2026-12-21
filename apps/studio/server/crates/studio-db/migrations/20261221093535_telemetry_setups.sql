-- An application added from Slack's Set it up dialog. The sending key is never stored here:
-- `key_ref` names an `app_secrets` row owned by `created_by`, so only that admin can open it.
-- Studio deletes that row when the admin says it is stored or when `key_expires_at` passes,
-- then clears `key_ref`. The Slack fields say where to reply when the first batch arrives,
-- or, after 24 hours without one, what to check.
CREATE TABLE telemetry_setups (
    id UUID PRIMARY KEY,
    operation TEXT NOT NULL UNIQUE CHECK (char_length(operation) BETWEEN 1 AND 256),
    org_id UUID NOT NULL,
    project_id UUID NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    created_by UUID NOT NULL,
    credential_id UUID NOT NULL,
    name TEXT NOT NULL CHECK (char_length(name) BETWEEN 1 AND 128),
    environment TEXT NOT NULL CHECK (char_length(environment) BETWEEN 1 AND 64),
    repository TEXT,
    host TEXT,
    host_label TEXT,
    host_url TEXT CHECK (host_url ~ '^https://'),
    thread_id UUID,
    key_ref TEXT,
    key_expires_at TIMESTAMPTZ NOT NULL,
    install_id UUID NOT NULL,
    channel TEXT NOT NULL,
    thread_ts TEXT NOT NULL,
    first_batch_at TIMESTAMPTZ,
    timed_out_at TIMESTAMPTZ,
    revoked_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX telemetry_setups_waiting_idx ON telemetry_setups (created_at)
    WHERE first_batch_at IS NULL AND revoked_at IS NULL;
CREATE INDEX telemetry_setups_keys_idx ON telemetry_setups (created_by, project_id)
    WHERE key_ref IS NOT NULL;
