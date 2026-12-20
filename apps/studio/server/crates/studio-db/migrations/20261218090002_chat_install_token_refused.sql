-- When Slack refused the install's bot token (invalid_auth, account_inactive, token_revoked or
-- not_authed), so Settings asks an admin to reconnect. NULL while the token works.
ALTER TABLE chat_installs ADD COLUMN IF NOT EXISTS token_refused_at timestamptz;
