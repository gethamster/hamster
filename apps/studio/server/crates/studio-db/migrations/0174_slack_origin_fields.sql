-- The bridge used to recover Slack's channel and thread by splitting
-- thread_key on the first ':'. Slack's message event types `channel` and
-- `ts` as strings and does not forbid ':' in either, so that split is not
-- a decode. Store the two values the event already gave us.
--
-- Backfill only when one chat_asks row packs to this key. Two different
-- pairs can pack to the same string, and then the row is left unset rather
-- than guessed. Email and other channel rows have no ask and stay unset;
-- the Slack bridge posts only when both fields are present.

ALTER TABLE intelligence_channel_threads
    ADD COLUMN origin_channel text,
    ADD COLUMN origin_thread text;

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
