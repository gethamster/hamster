-- The delivery question currently waiting for a reply in the Slack thread. Cleared once
-- the reply is passed to the delivery, or when the question is no longer open.
ALTER TABLE chat_deliveries
    ADD COLUMN open_question uuid;
