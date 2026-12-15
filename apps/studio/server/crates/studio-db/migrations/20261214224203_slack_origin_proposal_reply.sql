-- An origin proposal keeps its Slack reply across revisions, reviews and event replays.
ALTER TABLE slack_thread_list_events
    ADD COLUMN reply_ts text,
    ADD COLUMN reply_body_hash text,
    ADD COLUMN reply_claim_until timestamptz;
