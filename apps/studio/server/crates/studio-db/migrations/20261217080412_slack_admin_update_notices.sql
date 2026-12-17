-- The Slack app update DM each org admin got, so Studio can edit it in place to say the update
-- is done once any admin applies it. `settled_at` is set once the edit is done or can never be.
CREATE TABLE IF NOT EXISTS chat_install_update_notices (
    id uuid PRIMARY KEY,
    install_id uuid NOT NULL REFERENCES chat_installs(id) ON DELETE CASCADE,
    external_user_id text NOT NULL CHECK (char_length(external_user_id) BETWEEN 1 AND 512),
    channel_id text NOT NULL CHECK (char_length(channel_id) BETWEEN 1 AND 256),
    message_ts text NOT NULL CHECK (char_length(message_ts) BETWEEN 1 AND 64),
    from_version bigint NOT NULL,
    target_version bigint NOT NULL,
    settled_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS chat_install_update_notices_open_idx
    ON chat_install_update_notices (install_id) WHERE settled_at IS NULL;
-- Who started a waiting app update, so the done card can name them after consent.
ALTER TABLE chat_setups ADD COLUMN IF NOT EXISTS initiated_by uuid;
