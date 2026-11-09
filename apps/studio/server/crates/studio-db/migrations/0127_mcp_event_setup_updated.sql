-- Webhooks may name setup.updated: a browser setup step (GitHub connect, coding
-- subscription sign-in) finished or failed. Existing rows name only the first three
-- events, so the widened check holds for them; NOT VALID skips the table scan.
ALTER TABLE mcp_event_subscriptions DROP CONSTRAINT mcp_event_subscriptions_event_check;
ALTER TABLE mcp_event_subscriptions
    ADD CONSTRAINT mcp_event_subscriptions_event_check
    CHECK (event IN ('discovery.updated', 'thread.updated', 'decision.requested', 'setup.updated')) NOT VALID;
