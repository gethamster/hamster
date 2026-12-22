-- Every telemetry application Studio added, from Settings or Slack: which project it sends
-- for and who added it. Signals keeps the application itself; this is Studio's record, written
-- after Signals answers (a replay repairs a crash in between). `revoked_at` is set when Studio
-- revokes it.
CREATE TABLE telemetry_applications (
    credential_id UUID PRIMARY KEY,
    project_id UUID NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    environment TEXT NOT NULL CHECK (char_length(environment) BETWEEN 1 AND 128),
    created_by UUID REFERENCES users(id) ON DELETE SET NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    revoked_at TIMESTAMPTZ
);

CREATE INDEX telemetry_applications_project_idx ON telemetry_applications (project_id)
    WHERE revoked_at IS NULL;

-- An application added from Slack's Set it up dialog. The sending key is never stored here:
-- `key_ref` names an `app_secrets` row owned by `created_by`, so only that admin can open it.
-- Studio deletes that row when the admin says it is stored or when `key_expires_at` passes,
-- then clears `key_ref`. The Slack fields say where to
-- reply when the first batch arrives, or, after 24 hours without one, what to check.
CREATE TABLE telemetry_setups (
    id UUID PRIMARY KEY,
    operation TEXT NOT NULL UNIQUE CHECK (char_length(operation) BETWEEN 1 AND 256),
    org_id UUID NOT NULL,
    project_id UUID NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    created_by UUID NOT NULL,
    credential_id UUID NOT NULL UNIQUE
        REFERENCES telemetry_applications(credential_id) ON DELETE CASCADE,
    name TEXT NOT NULL CHECK (char_length(name) BETWEEN 1 AND 128),
    repository TEXT,
    host TEXT,
    host_label TEXT,
    host_url TEXT CHECK (host_url ~ '^https://'),
    thread_id UUID,
    key_ref TEXT,
    key_expires_at TIMESTAMPTZ NOT NULL,
    -- Moves with a reinstall; NULL once the install is gone, so no reply can be posted.
    install_id UUID REFERENCES chat_installs(id) ON DELETE SET NULL,
    channel TEXT NOT NULL,
    thread_ts TEXT NOT NULL,
    first_batch_at TIMESTAMPTZ,
    timed_out_at TIMESTAMPTZ,
    revoked_at TIMESTAMPTZ,
    -- When the watcher first claimed the Slack reply it still owes. A failed post is retried
    -- until 24 hours after this, so retries keep it. Cleared when that reply is posted or
    -- given up; a batch found by Check again starts it afresh. NULL means no reply is owed.
    reply_claimed_at TIMESTAMPTZ,
    -- The next time a watcher pass may read Signals for it. A pass claims due rows by moving
    -- this forward, so across all pods each waiting setup is read about once per interval.
    next_check_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX telemetry_setups_waiting_idx ON telemetry_setups (next_check_at)
    WHERE first_batch_at IS NULL AND timed_out_at IS NULL AND revoked_at IS NULL;
CREATE INDEX telemetry_setups_keys_idx ON telemetry_setups (created_by, project_id)
    WHERE key_ref IS NOT NULL;
