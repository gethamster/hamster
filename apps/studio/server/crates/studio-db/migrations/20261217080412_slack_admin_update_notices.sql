-- The Slack app update DMs sent to org admins (channel, ts, versions), so Studio can edit them
-- in place to say the update is done once any admin applies it. NULL when none are open.
ALTER TABLE chat_installs ADD COLUMN IF NOT EXISTS update_notice_messages jsonb;
-- Who started a waiting app update, so the done card can name them after consent.
ALTER TABLE chat_setups ADD COLUMN IF NOT EXISTS initiated_by uuid;
