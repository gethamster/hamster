-- Record per-connection opt-out from the automatic agent-kit check on MCP read /.
ALTER TABLE agent_connections
    ADD COLUMN IF NOT EXISTS agent_kit_declined_at TIMESTAMPTZ;
