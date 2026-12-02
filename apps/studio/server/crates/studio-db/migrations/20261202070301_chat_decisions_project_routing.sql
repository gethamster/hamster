-- Multi-project Slack auto-routing: record each Jev project-routing call in chat_decisions
-- alongside ambient_engagement and addressee. Every existing row already satisfies this check,
-- so the new constraint is added NOT VALID without a table scan.
ALTER TABLE chat_decisions DROP CONSTRAINT chat_decisions_kind_check;
ALTER TABLE chat_decisions ADD CONSTRAINT chat_decisions_kind_check
    CHECK (kind IN ('ambient_engagement', 'addressee', 'project_routing')) NOT VALID;

-- Short-lived pending project clarifications so a reply with the project name (in a channel
-- thread without re-mentioning the bot, or in a flat DM) resumes the saved original ask in the
-- chosen project without losing the request.
CREATE TABLE chat_project_clarifications (
    install_id uuid NOT NULL REFERENCES chat_installs(id) ON DELETE CASCADE,
    conversation_id text NOT NULL CHECK (char_length(conversation_id) BETWEEN 1 AND 512),
    thread_id text NOT NULL CHECK (char_length(thread_id) BETWEEN 1 AND 512),
    external_user_id text NOT NULL CHECK (char_length(external_user_id) BETWEEN 1 AND 512),
    original_text text NOT NULL CHECK (char_length(original_text) <= 8000),
    candidate_project_ids uuid[] NOT NULL,
    expires_at timestamptz NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (install_id, conversation_id, thread_id)
);

CREATE INDEX chat_project_clarifications_user_lookup
    ON chat_project_clarifications (install_id, conversation_id, external_user_id, expires_at DESC);
