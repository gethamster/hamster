-- The project a linked Slack member chose with `/hamster project` for their direct messages.
-- NULL until they choose one: a Slack install has no project of its own. Read only while the
-- member can still read that project. Studio carries earlier choices over when it starts
-- (`chat::command::carry_over_dm_projects`).
ALTER TABLE chat_links ADD COLUMN IF NOT EXISTS dm_project_id uuid;
