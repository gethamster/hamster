-- no-transaction
-- Naming conversations asks, each time Chief's dispatch is idle, which untitled conversation has a
-- finished turn or an open question. Without this index that reads every conversation event.
-- It holds only the events that query asks for.
-- A failed concurrent build leaves an invalid index, and IF NOT EXISTS then skips it on
-- the retry. Nothing drops it here: after a failed run, drop it by hand before retrying,
-- and check pg_index.indisvalid after the deploy.
CREATE INDEX CONCURRENTLY IF NOT EXISTS conversation_events_naming
    ON conversation_events (conversation_id)
    WHERE event->>'type' IN ('turn.completed', 'input.requested');
