-- Slack answer stream.
ALTER TABLE chat_asks ADD COLUMN slack_stream_ts text;
ALTER TABLE chat_asks ADD COLUMN slack_stream_attached boolean NOT NULL DEFAULT false;
