-- What a Chief conversation shows in Studio's search and over MCP (`read discovery`), stored once
-- instead of read from every transcript (integrations/conversations/summary.rs):
--   title           written when the first turn settles: a person's rename, the thread or document
--                   the turn produced, the question Chief asked an agent's ask, or the first ask's
--                   first sentence. NULL until then.
--   title_source    which of those the title came from.
--   started_by      who started it: 'studio' (the member, in Studio), 'own_agent' (the member's own
--                   MCP connection), 'teammate_agent' or 'automation'. Set at creation, never changed.
--   started_client  the agent connection's own name ("Claude Code"), for 'own_agent'. NULL otherwise
--                   and for asks made before this column: Studio did not record the connection.
ALTER TABLE agent_conversations
    ADD COLUMN title text,
    ADD COLUMN title_source text,
    ADD COLUMN started_by text NOT NULL DEFAULT 'studio',
    ADD COLUMN started_client text;

-- The columns are new: every existing row is NULL or 'studio', which satisfies each check, so
-- NOT VALID skips scans that cannot fail.
ALTER TABLE agent_conversations
    ADD CONSTRAINT agent_conversations_title_check
    CHECK (title IS NULL OR char_length(title) BETWEEN 1 AND 200) NOT VALID;
ALTER TABLE agent_conversations
    ADD CONSTRAINT agent_conversations_title_source_check
    CHECK (title_source IS NULL OR title_source IN ('person', 'thread', 'document', 'question', 'message')) NOT VALID;
ALTER TABLE agent_conversations
    ADD CONSTRAINT agent_conversations_started_by_check
    CHECK (started_by IN ('studio', 'own_agent', 'teammate_agent', 'automation')) NOT VALID;
ALTER TABLE agent_conversations
    ADD CONSTRAINT agent_conversations_started_client_check
    CHECK (started_client IS NULL OR char_length(started_client) BETWEEN 1 AND 200) NOT VALID;

-- Asks made through MCP before this migration were started by the member's own agent.
UPDATE agent_conversations SET started_by = 'own_agent'
WHERE creation_operation LIKE 'mcp-invocation-%';

-- What each conversation produced, written as Studio copies its events: the threads it opened
-- and the documents it published, with the title to show.
CREATE TABLE agent_conversation_outputs (
    conversation_id uuid NOT NULL REFERENCES agent_conversations (id),
    kind text NOT NULL CHECK (kind IN ('thread', 'document')),
    target_id uuid NOT NULL,
    title text NOT NULL CHECK (char_length(title) BETWEEN 1 AND 300),
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (conversation_id, kind, target_id)
);

-- A question from a conversation whose session ended, which the person dismissed or answered by
-- replying in the conversation. Keyed by the question, not its session: a later session that
-- shows the same question again does not bring it back.
CREATE TABLE conversation_question_dismissals (
    conversation_id uuid NOT NULL REFERENCES agent_conversations (id),
    input_request_id text NOT NULL CHECK (char_length(input_request_id) BETWEEN 1 AND 512),
    reason text NOT NULL CHECK (reason IN ('dismissed', 'replied')),
    dismissed_by uuid NOT NULL,
    dismissed_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (conversation_id, input_request_id)
);
