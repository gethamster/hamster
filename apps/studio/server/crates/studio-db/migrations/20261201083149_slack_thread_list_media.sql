-- Tracks media items (images and uploaded videos) mirrored into a Slack 2-way sync
-- thread-list channel so detaching or deleting media in Hamster cleans up the mirrored
-- Slack file (files.delete) or message (chat.delete / chat.update).

CREATE TABLE slack_thread_list_media (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    install_id uuid NOT NULL REFERENCES chat_installs(id) ON DELETE CASCADE,
    resource_id uuid NOT NULL,
    media_id uuid NOT NULL,
    channel_id text NOT NULL CHECK (char_length(channel_id) BETWEEN 1 AND 256),
    message_ts text CHECK (message_ts IS NULL OR char_length(message_ts) BETWEEN 1 AND 64),
    slack_file_id text CHECK (slack_file_id IS NULL OR char_length(slack_file_id) BETWEEN 1 AND 64),
    media_only boolean NOT NULL DEFAULT false,
    message_text text,
    actor_name text CHECK (actor_name IS NULL OR char_length(actor_name) BETWEEN 1 AND 256),
    images jsonb CHECK (images IS NULL OR jsonb_typeof(images) = 'array'),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    CHECK (message_ts IS NOT NULL OR slack_file_id IS NOT NULL)
);

CREATE INDEX slack_thread_list_media_lookup_idx
    ON slack_thread_list_media (media_id, resource_id);

CREATE INDEX slack_thread_list_media_message_idx
    ON slack_thread_list_media (install_id, channel_id, message_ts)
    WHERE message_ts IS NOT NULL;

CREATE UNIQUE INDEX slack_thread_list_media_file_uniq
    ON slack_thread_list_media (install_id, resource_id, media_id, slack_file_id)
    WHERE slack_file_id IS NOT NULL;

CREATE UNIQUE INDEX slack_thread_list_media_msg_uniq
    ON slack_thread_list_media (install_id, resource_id, media_id, channel_id, message_ts)
    WHERE message_ts IS NOT NULL AND slack_file_id IS NULL;
