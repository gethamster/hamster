-- Chief's questions end themselves when the work they were about moved on (decision "Chief's
-- questions to people are short, actionable and end when moot"; integrations/conversations/
-- questions.rs). A question whose session ended is still read from conversation_sessions; this
-- table holds the other endings, keyed by the question like conversation_question_dismissals, so
-- a later session that shows the same question again does not bring it back.
--   reason  change_raised   a change was raised on the question's thread after it was asked
--           change_merged   a change on that thread was merged after it was asked
--           thread_done     the thread was closed out as done after it was asked
--           thread_stopped  a member marked the thread done or stopped after it was asked
--           source_gone     what the question was about changed or can no longer be read
CREATE TABLE conversation_question_endings (
    conversation_id uuid NOT NULL REFERENCES agent_conversations (id) ON DELETE CASCADE,
    input_request_id text NOT NULL CHECK (char_length(input_request_id) BETWEEN 1 AND 512),
    reason text NOT NULL CHECK (reason IN (
        'change_raised', 'change_merged', 'thread_done', 'thread_stopped', 'source_gone'
    )),
    ended_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (conversation_id, input_request_id)
);

-- Titles from the ask itself, for conversations whose stored events cannot title them (an ask
-- over MCP whose first turn's events were not kept): 'ask' is the ask's thread or first
-- sentence, 'fallback' marks one with nothing to title it from, so the backfill leaves it.
-- Every existing row has an earlier source, so the wider check is added NOT VALID.
ALTER TABLE agent_conversations DROP CONSTRAINT agent_conversations_title_source_check;
ALTER TABLE agent_conversations
    ADD CONSTRAINT agent_conversations_title_source_check
    CHECK (title_source IS NULL OR title_source IN (
        'person', 'thread', 'document', 'question', 'message', 'ask', 'fallback'
    )) NOT VALID;
