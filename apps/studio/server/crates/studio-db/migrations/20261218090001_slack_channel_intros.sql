-- The Slack channels that already got a one-time intro, as 'alignment:<channel>' and
-- 'list:<channel>'. An app update or a reconnect to the same workspace carries the list to the
-- new install, so choosing a channel again does not post its intro again. NULL when none.
ALTER TABLE chat_installs ADD COLUMN IF NOT EXISTS channel_intros text[];
