-- Partial index for event-driven next_answer wakeup by invocation_id on open chat asks.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX chat_asks_open_invocation ON chat_asks (invocation_id) WHERE state IN ('working', 'waiting');
