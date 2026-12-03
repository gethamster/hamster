-- Slack ambient brainstorm-to-thread and opt-in teammate loop-in
-- (features/slack-ambient-brainstorm-to-thread.md, b2f9c5f0).
--
-- 1. Allow 'offer_thread' as a Tier 2 suggested_mode on chat_decisions. Every existing row
--    already satisfies the previous subset, so the widened check is added NOT VALID and
--    needs no table scan.
ALTER TABLE chat_decisions DROP CONSTRAINT chat_decisions_suggested_mode_check;
ALTER TABLE chat_decisions ADD CONSTRAINT chat_decisions_suggested_mode_check
    CHECK (suggested_mode IN ('reply', 'react', 'stay_silent', 'offer_thread')) NOT VALID;

-- 2. Store each ambient brainstorm-to-thread offer card posted in a chat thread, its draft
--    title/brief, linked brainstorm speakers, suggested teammates (with 1-line reasons), and
--    its interactive click outcome. The unique index enforces at most one offer card per chat
--    thread, ever.
CREATE TABLE chat_thread_offers (
    id uuid PRIMARY KEY,
    install_id uuid NOT NULL REFERENCES chat_installs(id) ON DELETE CASCADE,
    org_id uuid NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
    project_id uuid NOT NULL,
    decision_id uuid NOT NULL REFERENCES chat_decisions(id) ON DELETE CASCADE,
    conversation_id text NOT NULL CHECK (char_length(conversation_id) BETWEEN 1 AND 512),
    thread_id text NOT NULL CHECK (char_length(thread_id) BETWEEN 1 AND 512),
    message_ts text CHECK (char_length(message_ts) BETWEEN 1 AND 128),
    title text NOT NULL CHECK (char_length(title) BETWEEN 1 AND 240),
    brief text NOT NULL CHECK (char_length(brief) BETWEEN 1 AND 4000),
    speakers jsonb NOT NULL DEFAULT '[]'::jsonb,
    suggestions jsonb NOT NULL DEFAULT '[]'::jsonb,
    state text NOT NULL DEFAULT 'open' CHECK (state IN ('open', 'started', 'dismissed')),
    hamster_thread_id uuid REFERENCES workspace_threads(id) ON DELETE SET NULL,
    acted_by uuid REFERENCES users(id) ON DELETE SET NULL,
    acted_event_id text CHECK (char_length(acted_event_id) <= 128),
    looped_in jsonb NOT NULL DEFAULT '[]'::jsonb,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    FOREIGN KEY (org_id, project_id) REFERENCES projects(org_id, id) ON DELETE CASCADE
);

CREATE UNIQUE INDEX chat_thread_offers_one_per_thread
    ON chat_thread_offers (install_id, conversation_id, thread_id);

CREATE INDEX chat_thread_offers_message
    ON chat_thread_offers (install_id, conversation_id, message_ts)
    WHERE message_ts IS NOT NULL;

CREATE INDEX chat_thread_offers_decision
    ON chat_thread_offers (decision_id);
