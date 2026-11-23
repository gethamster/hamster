-- A Slack thread that started work is an intelligence channel thread
-- (scopes/slack-direct-path-v1.md): one row per channel and thread, keyed
-- `<channel_id>:<thread_ts>`, with the install id as connection_id.
-- last_notice is the bridge post already sent. open_question is the delivery
-- question a reply in that thread answers.
--
-- origin_channel and origin_thread are the values Slack's message event
-- already gave us. Recovering them by splitting thread_key on the first ':'
-- is not a decode: Slack types `channel` and `ts` as strings and does not
-- forbid ':' in either.
--
-- Backfill only when one chat_asks row packs to this key. Two different
-- pairs can pack to the same string, and then the row is left unset rather
-- than guessed. Email and other channel rows have no ask and stay unset;
-- the Slack bridge posts only when both fields are present.

ALTER TABLE intelligence_channel_threads
    ADD COLUMN last_notice text,
    ADD COLUMN open_question uuid,
    ADD COLUMN origin_channel text,
    ADD COLUMN origin_thread text;

-- last_notice is added above, so every existing row is NULL and satisfies the
-- check: NOT VALID skips a scan that cannot fail.
ALTER TABLE intelligence_channel_threads
    ADD CONSTRAINT intelligence_channel_threads_last_notice_check
        CHECK (char_length(last_notice) <= 128) NOT VALID;

-- The bridge finds the origin from the delivery it is reporting.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX intelligence_channel_threads_resource
    ON intelligence_channel_threads (resource_id);

UPDATE intelligence_channel_threads AS t
SET origin_channel = a.conversation_id,
    origin_thread = a.thread_id
FROM chat_asks AS a
WHERE t.connection_id = a.install_id
  AND t.thread_key = a.conversation_id || ':' || a.thread_id
  AND NOT EXISTS (
      SELECT 1
      FROM chat_asks AS other
      WHERE other.install_id = a.install_id
        AND other.conversation_id || ':' || other.thread_id = t.thread_key
        AND (other.conversation_id, other.thread_id)
            IS DISTINCT FROM (a.conversation_id, a.thread_id)
  );
