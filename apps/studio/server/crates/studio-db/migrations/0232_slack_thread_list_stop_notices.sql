-- Tracks which linked organization admins have already been DM'd for a stopped Slack
-- thread-list channel so each admin receives at most one DM per stop incident. Rows are
-- cleared when the channel becomes eligible again or when a different channel (or Off)
-- is saved in Slack settings.

CREATE TABLE slack_thread_list_stop_notices (
    install_id uuid NOT NULL REFERENCES chat_installs(id) ON DELETE CASCADE,
    channel_id text NOT NULL CHECK (char_length(channel_id) BETWEEN 1 AND 256),
    reason text NOT NULL CHECK (char_length(reason) BETWEEN 1 AND 64),
    external_user_id text NOT NULL CHECK (char_length(external_user_id) BETWEEN 1 AND 256),
    notified_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (install_id, channel_id, reason, external_user_id)
);
