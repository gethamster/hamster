-- MCP Events adds decision.requested: a proposed knowledge document waits for the member to
-- accept or reject it. Existing rows name only the first two events, so the widened check
-- holds for them; 0101 validates it in its own transaction.
ALTER TABLE mcp_event_subscriptions DROP CONSTRAINT mcp_event_subscriptions_event_check;
ALTER TABLE mcp_event_subscriptions
    ADD CONSTRAINT mcp_event_subscriptions_event_check
    CHECK (event IN ('discovery.updated', 'thread.updated', 'decision.requested')) NOT VALID;
