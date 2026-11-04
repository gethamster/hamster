-- Webhooks a member sets on one agent connection in Studio settings, for clients that
-- receive webhooks but never call events/subscribe (a Grok routine, a Cursor automation).
-- `auth_header` is sent as the Authorization header the receiver expects; like `secret`, it
-- is kept as given (Studio has no encryption-at-rest key for application columns).
ALTER TABLE mcp_event_subscriptions
    ADD COLUMN origin text NOT NULL DEFAULT 'client',
    ADD COLUMN auth_header text;
-- Existing rows hold the defaults (origin 'client', no header), so both checks hold for them.
ALTER TABLE mcp_event_subscriptions
    ADD CONSTRAINT mcp_event_subscriptions_origin_check CHECK (origin IN ('client', 'studio')) NOT VALID;
ALTER TABLE mcp_event_subscriptions
    ADD CONSTRAINT mcp_event_subscriptions_auth_header_check CHECK (char_length(auth_header) <= 4096) NOT VALID;
