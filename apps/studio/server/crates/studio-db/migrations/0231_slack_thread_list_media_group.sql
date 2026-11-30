-- Tracks the most recent consecutive image-only reply posted under a thread-list parent
-- so follow-up image-only uploads from the same person update that Slack message in place
-- via chat.update instead of posting a separate reply per image.
-- Cleared whenever a non-image reply is posted or the parent moves.

ALTER TABLE slack_thread_list_rows
    ADD COLUMN last_media_ts text
        CHECK (last_media_ts IS NULL OR char_length(last_media_ts) BETWEEN 1 AND 64),
    ADD COLUMN last_media_actor text
        CHECK (last_media_actor IS NULL OR char_length(last_media_actor) BETWEEN 1 AND 256),
    ADD COLUMN last_media_images jsonb
        CHECK (last_media_images IS NULL OR jsonb_typeof(last_media_images) = 'array');
