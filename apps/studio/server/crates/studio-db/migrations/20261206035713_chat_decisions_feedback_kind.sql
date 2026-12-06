-- The origin feedback loop records whether a Slack reply is feedback on the work as a
-- chat_decisions row of kind 'feedback', which the check refused, so every such reply outside the
-- two-way sync channel failed. Every existing row already satisfies the wider check, so it is
-- added NOT VALID without a table scan.
ALTER TABLE chat_decisions DROP CONSTRAINT chat_decisions_kind_check;
ALTER TABLE chat_decisions ADD CONSTRAINT chat_decisions_kind_check
    CHECK (kind IN ('ambient_engagement', 'addressee', 'project_routing', 'feedback')) NOT VALID;
