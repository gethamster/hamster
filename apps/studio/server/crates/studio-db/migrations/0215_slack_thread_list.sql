-- One private Slack channel per install is the thread list. Null means the list is off.
-- The channel id is Slack's, not a name. slack_thread_list_rows is the parent message
-- for one thread in that channel. parent_body_hash skips an edit when the parent text
-- has not changed. slack_thread_list_events is activity already copied into the Slack
-- thread, so a replayed bridge event does not post twice.

ALTER TABLE chat_installs
    ADD COLUMN thread_list_channel text
        CHECK (thread_list_channel IS NULL OR char_length(thread_list_channel) BETWEEN 1 AND 256);

CREATE TABLE slack_thread_list_rows (
    install_id uuid NOT NULL REFERENCES chat_installs(id) ON DELETE CASCADE,
    resource_id uuid NOT NULL,
    channel_id text NOT NULL CHECK (char_length(channel_id) BETWEEN 1 AND 256),
    parent_ts text NOT NULL CHECK (char_length(parent_ts) BETWEEN 1 AND 64),
    parent_body_hash text NOT NULL CHECK (char_length(parent_body_hash) BETWEEN 1 AND 128),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (install_id, resource_id)
);

CREATE TABLE slack_thread_list_events (
    install_id uuid NOT NULL REFERENCES chat_installs(id) ON DELETE CASCADE,
    resource_id uuid NOT NULL,
    event_key text NOT NULL CHECK (char_length(event_key) BETWEEN 1 AND 256),
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (install_id, resource_id, event_key)
);
