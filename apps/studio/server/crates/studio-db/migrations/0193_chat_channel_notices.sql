-- chat_channel_notices: the one-time notice the bot posts in a channel when it first keeps an
-- unaddressed message there (features/slack-and-teams-team-bots.md, section 10). The row is
-- written only after the post succeeds, so a failed post is tried again on a later message.
CREATE TABLE chat_channel_notices (
    install_id uuid NOT NULL REFERENCES chat_installs(id) ON DELETE CASCADE,
    conversation_id text NOT NULL CHECK (char_length(conversation_id) BETWEEN 1 AND 512),
    posted_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (install_id, conversation_id)
);
