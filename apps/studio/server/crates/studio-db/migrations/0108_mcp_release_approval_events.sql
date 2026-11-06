-- Widen the event constraint. Existing subscriptions satisfy the new check.
ALTER TABLE mcp_event_subscriptions DROP CONSTRAINT mcp_event_subscriptions_event_check;
ALTER TABLE mcp_event_subscriptions
    ADD CONSTRAINT mcp_event_subscriptions_event_check
    CHECK (event IN ('discovery.updated', 'thread.updated', 'decision.requested', 'release.approval.requested')) NOT VALID;
