-- Optional per-project channel overrides for the Slack thread list.
-- Absence of a row means the project inherits chat_installs.thread_list_channel.
-- A row with a non-null channel_id routes that project's threads to that private Slack channel.
-- A row with channel_id IS NULL explicitly disables thread-list sync for that project ("Off").

CREATE TABLE slack_thread_list_project_channels (
    install_id uuid NOT NULL REFERENCES chat_installs(id) ON DELETE CASCADE,
    project_id uuid NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    channel_id text CHECK (channel_id IS NULL OR char_length(channel_id) BETWEEN 1 AND 256),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (install_id, project_id)
);

CREATE INDEX slack_thread_list_project_channels_install_channel_idx
    ON slack_thread_list_project_channels (install_id, channel_id)
    WHERE channel_id IS NOT NULL;
