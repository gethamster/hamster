-- Mute, quiet and stop words for the Slack bot (features/slack-and-teams-team-bots.md, sections
-- 3.1, 3.3 and 7).
--
-- chat_asks.stopped_at: the ask's starter sent a stop word. Their unmentioned replies in that
-- thread run no turn until they mention the app again.
ALTER TABLE chat_asks ADD COLUMN stopped_at timestamptz;

-- chat_quiet: `/hamster quiet on` keeps one person's messages out of ambient engagement.
-- Mentions and direct messages still work.
CREATE TABLE chat_quiet (
    install_id uuid NOT NULL REFERENCES chat_installs(id) ON DELETE CASCADE,
    external_user_id text NOT NULL CHECK (char_length(external_user_id) BETWEEN 1 AND 512),
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (install_id, external_user_id)
);

-- chat_mute_notes: a person who mentions the app in a muted channel or thread gets one private
-- note per mute on how to unmute. The row is the proof they got it; a newer mute resets it.
CREATE TABLE chat_mute_notes (
    install_id uuid NOT NULL REFERENCES chat_installs(id) ON DELETE CASCADE,
    conversation_id text NOT NULL CHECK (char_length(conversation_id) BETWEEN 1 AND 512),
    thread_id text NOT NULL DEFAULT '' CHECK (char_length(thread_id) <= 512),
    external_user_id text NOT NULL CHECK (char_length(external_user_id) BETWEEN 1 AND 512),
    noted_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (install_id, conversation_id, thread_id, external_user_id)
);
