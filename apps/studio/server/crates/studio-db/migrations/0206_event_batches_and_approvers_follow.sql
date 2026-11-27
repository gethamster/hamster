-- Every webhook takes its events in batches: held a few seconds and sent as one payload when
-- several arrive together (`system_mcp::events::batch`); one event alone keeps today's shape.
-- A webhook that needs one event per call turns it off (`batch=off`). An MCP Events client
-- subscription hears only the event names it was offered, so it batches only when it asks.
ALTER TABLE mcp_event_subscriptions ADD COLUMN batch boolean NOT NULL DEFAULT true;
UPDATE mcp_event_subscriptions SET batch = false WHERE origin <> 'studio';

-- Approving a change now follows its thread, so the approver hears it merged, published and
-- live. Members who approved a change before follow its thread from now on; an earlier
-- unsubscribe is kept. Both tables are small.
INSERT INTO thread_subscriptions (thread_id, member_id, org_id, reason)
SELECT DISTINCT s.thread_id, s.approved_by, r.org_id, 'decided'
FROM source_submissions s
JOIN resources r ON r.id = s.thread_id AND r.kind = 'thread'
JOIN users u ON u.id = s.approved_by
WHERE s.approved_by IS NOT NULL
ON CONFLICT (thread_id, member_id) DO NOTHING;
