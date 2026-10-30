-- ADR 0008: Studio owns conversation transcripts. A harness session is execution state in a
-- sandbox; each generation records the session that served a conversation, and every event
-- it emitted is copied here so history survives the sandbox.

CREATE TABLE conversation_sessions (
    conversation_id uuid NOT NULL REFERENCES agent_conversations(id),
    generation bigint NOT NULL CHECK (generation > 0),
    harness_session_id text NOT NULL CHECK (length(harness_session_id) BETWEEN 1 AND 256),
    state text NOT NULL DEFAULT 'active' CHECK (state IN ('active', 'ended')),
    ended_reason text CHECK ((state = 'ended') = (ended_reason IS NOT NULL)),
    -- Highest harness event index copied into conversation_events; -1 before the first.
    synced_index bigint NOT NULL DEFAULT -1 CHECK (synced_index >= -1),
    synced_at timestamptz,
    last_activity_at timestamptz NOT NULL DEFAULT now(),
    created_at timestamptz NOT NULL DEFAULT now(),
    ended_at timestamptz,
    PRIMARY KEY (conversation_id, generation)
);

CREATE UNIQUE INDEX conversation_sessions_one_active
    ON conversation_sessions (conversation_id) WHERE state = 'active';

CREATE INDEX conversation_sessions_due
    ON conversation_sessions (last_activity_at) WHERE state = 'active';

CREATE TABLE conversation_events (
    conversation_id uuid NOT NULL,
    generation bigint NOT NULL,
    harness_index bigint NOT NULL CHECK (harness_index >= 0),
    -- The harness event as emitted, with authorization material redacted.
    event jsonb NOT NULL,
    recorded_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (conversation_id, generation, harness_index),
    FOREIGN KEY (conversation_id, generation)
        REFERENCES conversation_sessions (conversation_id, generation)
);

-- Sessions bound before this migration become generation 1; their events are copied on the
-- next sync while the sandbox that holds them still exists.
INSERT INTO conversation_sessions (conversation_id, generation, harness_session_id)
SELECT id, 1, harness_session_id
FROM agent_conversations
WHERE harness_session_id IS NOT NULL;
