-- Persist Slack file metadata (id + name only; no tokens or private URLs) on buffered
-- ambient messages so images shared in an ambient brainstorm can be ingested when a
-- participant starts a Hamster thread from the offer card.
ALTER TABLE chat_ambient_messages
    ADD COLUMN IF NOT EXISTS files JSONB NOT NULL DEFAULT '[]'::jsonb;
