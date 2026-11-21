-- The failure, submitted change, or merge already posted into the Slack thread.
-- A new value is posted once; the phase notice stays in last_notice.
ALTER TABLE chat_deliveries
    ADD COLUMN outcome text;

ALTER TABLE chat_deliveries
    ADD CONSTRAINT chat_deliveries_outcome_check CHECK (char_length(outcome) <= 200);
