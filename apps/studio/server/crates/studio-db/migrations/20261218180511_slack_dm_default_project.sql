-- The project a linked Slack member chose with `/hamster project` for their direct messages.
-- NULL until they choose one: a Slack install has no project of its own, and the project of the
-- member's Slack grant is set at link time, so it is not a choice. Read only while the member can
-- still read that project.
ALTER TABLE chat_links ADD COLUMN IF NOT EXISTS dm_project_id uuid;
