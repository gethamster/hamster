-- A Slack thread that started work is an intelligence channel thread
-- (scopes/slack-direct-path-v1.md): one row per channel and thread, keyed
-- `<channel_id>:<thread_ts>`, with the install id as connection_id.
-- last_notice is the bridge post already sent. open_question is the delivery
-- question a reply in that thread answers.

ALTER TABLE intelligence_channel_threads
    ADD COLUMN last_notice text,
    ADD COLUMN open_question uuid,
    ADD CONSTRAINT intelligence_channel_threads_last_notice_check
        CHECK (char_length(last_notice) <= 128);

-- The bridge finds the origin from the delivery it is reporting.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX intelligence_channel_threads_resource
    ON intelligence_channel_threads (resource_id);
