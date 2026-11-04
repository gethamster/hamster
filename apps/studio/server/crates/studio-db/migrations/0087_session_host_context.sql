-- A session generation remembers the stable host context (member, conversation, thread
-- opening) it was last given as durable agent context, and the delivery that carried it.
-- Studio sends that context again only when it changes, so each turn's cached prompt prefix
-- stays intact. Existing generations have neither and receive the context on their next message.
ALTER TABLE conversation_sessions ADD COLUMN host_context_sha256 text;
ALTER TABLE conversation_sessions ADD COLUMN host_context_delivery text;
ALTER TABLE conversation_sessions
    ADD CONSTRAINT conversation_sessions_host_context_bounds
    CHECK (
        (host_context_sha256 IS NULL OR host_context_sha256 ~ '^[0-9a-f]{64}$')
        AND (host_context_delivery IS NULL OR length(host_context_delivery) BETWEEN 1 AND 512)
    ) NOT VALID; -- both columns are new and empty, so every existing row satisfies it
