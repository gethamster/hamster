-- The latest delivery's outcome for each MCP Events subscription (the test event when a
-- Studio-configured webhook is saved, then each event), so Settings can show whether the
-- receiver accepts events: when it last delivered, or when and why it last failed.
ALTER TABLE mcp_event_subscriptions
    ADD COLUMN last_delivery_at timestamptz,
    ADD COLUMN last_delivery_error text;
-- Existing rows have no error yet, so the check holds for them.
ALTER TABLE mcp_event_subscriptions
    ADD CONSTRAINT mcp_event_subscriptions_last_delivery_error_check CHECK (char_length(last_delivery_error) <= 500) NOT VALID;
