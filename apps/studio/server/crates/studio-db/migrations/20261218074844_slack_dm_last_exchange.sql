-- no-transaction
-- Only retained human DM events are candidates. A shortcut or a failed turn
-- must also occupy its position even when it never created a Chief ask.
CREATE INDEX CONCURRENTLY chat_events_slack_dm_recent
    ON chat_events (install_id, (envelope->'event'->>'channel'), received_at DESC, event_id DESC)
    WHERE envelope->'event'->>'type' = 'message'
      AND envelope->'event'->>'channel_type' = 'im'
      AND envelope->'event'->>'bot_id' IS NULL
      AND coalesce(envelope->'event'->>'subtype','') NOT IN ('message_changed','message_deleted');
