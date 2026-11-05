-- Validate 0102's widened MCP Events event constraint in its own transaction.
ALTER TABLE mcp_event_subscriptions VALIDATE CONSTRAINT mcp_event_subscriptions_event_check;
