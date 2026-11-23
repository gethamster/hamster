-- Ambient engagement, shadow only (features/slack-and-teams-team-bots.md, "When the bot gets
-- involved", Tier 2). A channel an admin opts in has its unaddressed messages buffered; after a
-- quiet window the chat core searches knowledge, asks a decision model whether a short note
-- would help, and logs the answer. In shadow nothing is posted.
--
-- chat_channels: per-channel ambient policy. Only 'off' and 'shadow' for now; 'on' (posting)
-- comes with its own change once shadow precision is measured.
CREATE TABLE chat_channels (
    install_id uuid NOT NULL REFERENCES chat_installs(id) ON DELETE CASCADE,
    conversation_id text NOT NULL CHECK (char_length(conversation_id) BETWEEN 1 AND 512),
    ambient text NOT NULL DEFAULT 'off' CHECK (ambient IN ('off', 'shadow')),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (install_id, conversation_id)
);

-- chat_ambient_messages: the short-lived buffer of unaddressed messages in ambient channels,
-- keyed by the provider's event id so a retried delivery is stored once. Pruned after a day.
CREATE TABLE chat_ambient_messages (
    install_id uuid NOT NULL REFERENCES chat_installs(id) ON DELETE CASCADE,
    event_id text NOT NULL CHECK (char_length(event_id) BETWEEN 1 AND 512),
    conversation_id text NOT NULL CHECK (char_length(conversation_id) BETWEEN 1 AND 512),
    thread_id text NOT NULL CHECK (char_length(thread_id) BETWEEN 1 AND 512),
    message_id text NOT NULL CHECK (char_length(message_id) BETWEEN 1 AND 512),
    external_user_id text NOT NULL CHECK (char_length(external_user_id) BETWEEN 1 AND 512),
    text text NOT NULL CHECK (char_length(text) <= 40000),
    received_at timestamptz NOT NULL DEFAULT now(),
    -- Set when a decision covered this message, so a burst is decided once.
    decided_at timestamptz,
    PRIMARY KEY (install_id, event_id)
);
CREATE INDEX chat_ambient_messages_open
    ON chat_ambient_messages (install_id, conversation_id, thread_id, received_at)
    WHERE decided_at IS NULL;

-- chat_decisions: one row per decided burst, provider-neutral. Keyed by the burst's last event
-- so a restart mid-decision does not decide it twice. Keeps a short excerpt for labelling.
CREATE TABLE chat_decisions (
    id uuid PRIMARY KEY,
    install_id uuid NOT NULL REFERENCES chat_installs(id) ON DELETE CASCADE,
    conversation_id text NOT NULL CHECK (char_length(conversation_id) BETWEEN 1 AND 512),
    thread_id text NOT NULL CHECK (char_length(thread_id) BETWEEN 1 AND 512),
    last_event_id text NOT NULL CHECK (char_length(last_event_id) BETWEEN 1 AND 512),
    kind text NOT NULL CHECK (kind IN ('ambient_engagement')),
    -- vetoed: nothing cleared retrieval, no model call. decided: the model answered.
    -- failed: the model call failed or timed out; fail closed, nothing happens.
    outcome text NOT NULL CHECK (outcome IN ('vetoed', 'decided', 'failed')),
    should_engage boolean NOT NULL DEFAULT false,
    suggested_mode text CHECK (suggested_mode IN ('reply', 'react', 'stay_silent')),
    posted boolean NOT NULL DEFAULT false,
    provider text CHECK (char_length(provider) <= 256),
    model text CHECK (char_length(model) <= 256),
    latency_ms bigint,
    input_tokens bigint,
    -- Candidates with scores, the full answer vector, thresholds and the audience scope used.
    detail jsonb NOT NULL DEFAULT '{}'::jsonb,
    excerpt text CHECK (char_length(excerpt) <= 8000),
    failure text CHECK (char_length(failure) <= 512),
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX chat_decisions_once ON chat_decisions (install_id, last_event_id);
CREATE INDEX chat_decisions_channel ON chat_decisions (install_id, conversation_id, created_at);
