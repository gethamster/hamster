-- ADR 0008: a session generation remembers the sandbox binding that served it. When a
-- conversation's workspace or minion binding changes, the sandbox holding that session was
-- replaced, so Studio ends the generation and starts a new one instead of sending to it.
ALTER TABLE conversation_sessions ADD COLUMN route_binding uuid;
