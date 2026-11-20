-- Slack direct path v1 (scopes/slack-direct-path-v1.md): each organization connects its own
-- internal Slack app. The bot token and signing secret live in the secret store; these rows hold
-- only their references (Studio has no encryption-at-rest key for application columns, 0091).
CREATE TABLE slack_installs (
    id uuid PRIMARY KEY,
    org_id uuid NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
    slack_team_id text,
    slack_app_id text,
    bot_user_id text,
    signing_secret_reference text NOT NULL CHECK (char_length(signing_secret_reference) BETWEEN 1 AND 256),
    bot_token_reference text NOT NULL CHECK (char_length(bot_token_reference) BETWEEN 1 AND 256),
    created_by uuid REFERENCES users(id),
    verified_at timestamptz,
    revoked_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);
-- One active install per organization; a replaced install is revoked, not deleted.
CREATE UNIQUE INDEX slack_installs_one_active ON slack_installs (org_id) WHERE revoked_at IS NULL;

-- Each verified Slack Events API delivery, saved before Slack gets its answer. Slack's own
-- event_id is the key, so a retry or a replayed request changes nothing.
CREATE TABLE slack_events (
    install_id uuid NOT NULL REFERENCES slack_installs(id) ON DELETE CASCADE,
    event_id text NOT NULL CHECK (char_length(event_id) BETWEEN 1 AND 128),
    envelope jsonb NOT NULL,
    state text NOT NULL DEFAULT 'queued' CHECK (state IN ('queued', 'processing', 'done', 'failed', 'ignored')),
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts BETWEEN 0 AND 10),
    next_attempt_at timestamptz NOT NULL DEFAULT now(),
    failure_code text,
    received_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (install_id, event_id)
);
CREATE INDEX slack_events_due ON slack_events (next_attempt_at) WHERE state = 'queued';

-- Slack member bindings and connection requests come back (0107 narrowed both to email).
-- NOT VALID, as 0107 did, so no validating scan runs under lock.
ALTER TABLE intelligence_channel_bindings DROP CONSTRAINT intelligence_channel_bindings_provider_check;
ALTER TABLE intelligence_channel_bindings
    ADD CONSTRAINT intelligence_channel_bindings_provider_check
    CHECK (provider IN ('email', 'slack')) NOT VALID;

ALTER TABLE intelligence_connection_requests DROP CONSTRAINT intelligence_connection_requests_provider_check;
ALTER TABLE intelligence_connection_requests
    ADD CONSTRAINT intelligence_connection_requests_provider_check
    CHECK (provider IN ('claude', 'openai', 'grok', 'other', 'email', 'slack')) NOT VALID;
