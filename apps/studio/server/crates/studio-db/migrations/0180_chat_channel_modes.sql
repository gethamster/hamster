-- Per-channel ambient mode 'on' and channel or thread mutes (features/slack-and-teams-team-bots.md,
-- sections 6 and 7, as amended on 23 Nov 2026).
--
-- chat_channels.ambient now allows 'off', 'shadow' and 'on'. A channel with no row is 'on', and
-- the column default follows it. No existing row needs to change: 'off' and 'shadow' keep their
-- meaning, and the column is NOT NULL so no row is without a value. The new check is added
-- NOT VALID because every existing row already satisfies it (they are 'off' or 'shadow').
ALTER TABLE chat_channels DROP CONSTRAINT chat_channels_ambient_check;
ALTER TABLE chat_channels ADD CONSTRAINT chat_channels_ambient_check
    CHECK (ambient IN ('off', 'shadow', 'on')) NOT VALID;
ALTER TABLE chat_channels ALTER COLUMN ambient SET DEFAULT 'on';

-- chat_mutes: `/hamster mute` ends the bot's unprompted posts in a channel or one thread.
-- thread_id is '' for the whole channel. A null expires_at is forever; an expired row is
-- ignored and pruned. Mentions and direct messages are answered whatever is muted.
CREATE TABLE chat_mutes (
    install_id uuid NOT NULL REFERENCES chat_installs(id) ON DELETE CASCADE,
    conversation_id text NOT NULL CHECK (char_length(conversation_id) BETWEEN 1 AND 512),
    thread_id text NOT NULL DEFAULT '' CHECK (char_length(thread_id) <= 512),
    expires_at timestamptz,
    muted_by text NOT NULL CHECK (char_length(muted_by) BETWEEN 1 AND 512),
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (install_id, conversation_id, thread_id)
);
