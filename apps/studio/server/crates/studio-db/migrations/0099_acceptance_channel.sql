-- Where each knowledge decision was made: in Studio, on an MCP Apps card in the person's
-- agent host, or by System vocabulary (ADR 0012). Every new receipt must name its channel.
-- Receipts recorded before channels keep NULL and stay unvalidated: relabelling them would
-- be a separate backfill, after which the constraint can be validated.
ALTER TABLE knowledge_file_acceptances ADD COLUMN channel text;
ALTER TABLE knowledge_file_acceptances
    ADD CONSTRAINT knowledge_file_acceptances_channel_check
    CHECK (channel IS NOT NULL AND channel IN ('studio', 'mcp-app', 'system')) NOT VALID;
