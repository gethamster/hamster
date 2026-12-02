-- Multi-project Slack auto-routing: record each Jev project-routing call in chat_decisions
-- alongside ambient_engagement and addressee. Every existing row already satisfies this check,
-- so the new constraint is added NOT VALID without a table scan.
ALTER TABLE chat_decisions DROP CONSTRAINT chat_decisions_kind_check;
ALTER TABLE chat_decisions ADD CONSTRAINT chat_decisions_kind_check
    CHECK (kind IN ('ambient_engagement', 'addressee', 'project_routing')) NOT VALID;
