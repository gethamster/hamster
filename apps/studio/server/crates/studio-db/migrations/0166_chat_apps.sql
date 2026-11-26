-- Chat apps (scopes/slack-direct-path-v1.md): an organization connects its own app for a chat
-- provider (Slack first; Teams and Discord use the same tables). People ask the team's agent
-- from a chat and get answers in the same thread. Credentials live in the secret store; these
-- rows hold only their references (Studio has no encryption-at-rest key for application
-- columns, 0091).
CREATE TABLE chat_installs (
    id uuid PRIMARY KEY,
    org_id uuid NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
    provider text NOT NULL CHECK (provider IN ('slack')),
    -- The provider's workspace (Slack team), app and bot user, as the provider names them.
    workspace_id text NOT NULL CHECK (char_length(workspace_id) BETWEEN 1 AND 256),
    workspace_name text CHECK (char_length(workspace_name) <= 256),
    app_id text CHECK (char_length(app_id) BETWEEN 1 AND 256),
    app_user_id text NOT NULL CHECK (char_length(app_user_id) BETWEEN 1 AND 256),
    -- Set only for an app Studio made: the manifest version it has, and its OAuth client, kept
    -- so an update that adds permissions can ask the workspace again.
    app_version bigint CHECK (app_version >= 1),
    client_id text CHECK (char_length(client_id) BETWEEN 1 AND 256),
    client_reference text CHECK (char_length(client_reference) BETWEEN 1 AND 256),
    -- The shared secret that proves a request came from the provider (Slack's signing secret);
    -- empty for a provider that proves requests another way.
    verification_reference text CHECK (char_length(verification_reference) BETWEEN 1 AND 256),
    -- The credential the app posts with (Slack's bot token).
    token_reference text NOT NULL CHECK (char_length(token_reference) BETWEEN 1 AND 256),
    -- The project asks act in; chosen by an admin after connecting.
    project_id uuid REFERENCES projects(id) ON DELETE SET NULL,
    verified_at timestamptz,
    revoked_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);
-- One active install per organization and provider; a replaced install is revoked, not deleted.
CREATE UNIQUE INDEX chat_installs_one_active ON chat_installs (org_id, provider) WHERE revoked_at IS NULL;

-- Each verified delivery the app acts on, saved before the provider gets its answer. The
-- provider's own event id is the key, so a retry or a replayed request changes nothing.
-- Finished rows hold message text and are deleted after a few days (worker).
CREATE TABLE chat_events (
    install_id uuid NOT NULL REFERENCES chat_installs(id) ON DELETE CASCADE,
    event_id text NOT NULL CHECK (char_length(event_id) BETWEEN 1 AND 512),
    envelope jsonb NOT NULL,
    state text NOT NULL DEFAULT 'queued' CHECK (state IN ('queued', 'processing', 'done', 'failed', 'ignored')),
    attempts bigint NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    next_attempt_at timestamptz NOT NULL DEFAULT now(),
    failure_code text CHECK (char_length(failure_code) <= 512),
    received_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (install_id, event_id)
);
CREATE INDEX chat_events_due ON chat_events (received_at) WHERE state IN ('queued', 'processing');
CREATE INDEX chat_events_finished ON chat_events (updated_at) WHERE state IN ('done', 'ignored', 'failed');

-- A chat user linked to a member. The member confirmed it while signed in to Studio; the
-- connection is the member's own agent connection (client = provider) that asks act as.
CREATE TABLE chat_links (
    id uuid PRIMARY KEY,
    install_id uuid NOT NULL REFERENCES chat_installs(id) ON DELETE CASCADE,
    external_user_id text NOT NULL CHECK (char_length(external_user_id) BETWEEN 1 AND 512),
    actor_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    connection_id uuid NOT NULL REFERENCES agent_connections(id) ON DELETE CASCADE,
    revoked_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX chat_links_one_active ON chat_links (install_id, external_user_id) WHERE revoked_at IS NULL;

-- One-time link offers sent privately to a chat user. Only the token's hash is kept.
CREATE TABLE chat_link_offers (
    token_hash text PRIMARY KEY CHECK (char_length(token_hash) = 64),
    install_id uuid NOT NULL REFERENCES chat_installs(id) ON DELETE CASCADE,
    external_user_id text NOT NULL CHECK (char_length(external_user_id) BETWEEN 1 AND 512),
    expires_at timestamptz NOT NULL,
    used_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX chat_link_offers_user ON chat_link_offers (install_id, external_user_id, created_at);
CREATE INDEX chat_link_offers_expiry ON chat_link_offers (expires_at);

-- A chat thread that started a Discovery ask. Replies in the thread continue it; Studio posts
-- each answer once ('posting' is taken before the post, so a crash never posts twice).
-- 'waiting' means its questions were posted and the member answers them in Studio.
CREATE TABLE chat_asks (
    install_id uuid NOT NULL REFERENCES chat_installs(id) ON DELETE CASCADE,
    conversation_id text NOT NULL CHECK (char_length(conversation_id) BETWEEN 1 AND 512),
    thread_id text NOT NULL CHECK (char_length(thread_id) BETWEEN 1 AND 512),
    link_id uuid NOT NULL REFERENCES chat_links(id) ON DELETE CASCADE,
    invocation_id uuid NOT NULL,
    -- The provider event that last started or continued the ask: a re-run of it changes nothing.
    last_event_id text NOT NULL CHECK (char_length(last_event_id) BETWEEN 1 AND 512),
    state text NOT NULL DEFAULT 'working' CHECK (state IN ('working', 'waiting', 'posting', 'answered', 'failed')),
    next_check_at timestamptz NOT NULL DEFAULT now(),
    -- When the ask last started or continued; the thread stops following it after a day.
    started_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (install_id, conversation_id, thread_id)
);
CREATE INDEX chat_asks_due ON chat_asks (next_check_at) WHERE state IN ('working', 'waiting');

-- An app Studio created for the organization that waits for an admin to allow it in the
-- provider (OAuth). Finishing it makes the install, with `install_id` as its id; the secrets
-- are stored under that id from the start. The one-time state is kept only as its hash.
CREATE TABLE chat_setups (
    install_id uuid PRIMARY KEY,
    org_id uuid NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
    provider text NOT NULL CHECK (provider IN ('slack')),
    app_id text NOT NULL CHECK (char_length(app_id) BETWEEN 1 AND 256),
    client_id text NOT NULL CHECK (char_length(client_id) BETWEEN 1 AND 256),
    client_reference text NOT NULL CHECK (char_length(client_reference) BETWEEN 1 AND 256),
    verification_reference text CHECK (char_length(verification_reference) BETWEEN 1 AND 256),
    app_version bigint NOT NULL CHECK (app_version >= 1),
    state_hash text NOT NULL UNIQUE CHECK (char_length(state_hash) = 64),
    project_id uuid REFERENCES projects(id) ON DELETE SET NULL,
    verified_at timestamptz,
    -- Why the last attempt to finish failed, for the admin to read.
    failure text CHECK (char_length(failure) <= 512),
    expires_at timestamptz NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);
-- One waiting app per organization and provider; starting again replaces it.
CREATE UNIQUE INDEX chat_setups_one ON chat_setups (org_id, provider);
CREATE INDEX chat_setups_expiry ON chat_setups (expires_at);
