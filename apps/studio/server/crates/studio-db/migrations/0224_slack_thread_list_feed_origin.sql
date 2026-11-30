-- The list feed's subscriptions use origin 'chat-thread-list', beside 'chat'. Existing rows
-- are 'client', 'studio', or 'chat', so the wider check is added NOT VALID and holds for them.
ALTER TABLE mcp_event_subscriptions DROP CONSTRAINT mcp_event_subscriptions_origin_check;
ALTER TABLE mcp_event_subscriptions ADD CONSTRAINT mcp_event_subscriptions_origin_check
    CHECK (origin IN ('client', 'studio', 'chat', 'chat-thread-list')) NOT VALID;
