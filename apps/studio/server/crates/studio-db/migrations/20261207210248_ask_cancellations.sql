-- A Discovery ask its asker (or an admin) stopped while Chief was working on it or waiting for
-- an answer (integrations/conversations/cancel.rs). Chief's turn for that conversation is
-- cancelled in the workspace; this row is what makes the ask read `cancelled` afterwards, keyed
-- by the ask's own delivery (backend_operations.operation_id of its agent_message), so a later
-- follow-up in the same conversation is a new ask that is not cancelled.
--   operation_id  the cancel call's own key (?key=), so a retry with it applies once
--   stop          sent: Studio asked Chief's runtime to stop the turn
--                 withdrawn: the ask was still queued for a starting workspace and was never sent
CREATE TABLE conversation_ask_cancellations (
    conversation_id uuid NOT NULL REFERENCES agent_conversations (id) ON DELETE CASCADE,
    ask_operation text NOT NULL CHECK (char_length(ask_operation) BETWEEN 1 AND 512),
    cancelled_by uuid NOT NULL,
    operation_id text CHECK (operation_id IS NULL OR char_length(operation_id) BETWEEN 1 AND 128),
    stop text NOT NULL CHECK (stop IN ('sent', 'withdrawn')),
    cancelled_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (conversation_id, ask_operation)
);

-- The table is created empty just above, so the index builds at once.
-- squawk-ignore require-concurrent-index-creation
CREATE UNIQUE INDEX conversation_ask_cancellations_operation
    ON conversation_ask_cancellations (conversation_id, operation_id)
    WHERE operation_id IS NOT NULL;

-- A cancelled ask ends its open questions ('ask_cancelled'). Every existing row has one of the
-- earlier reasons, so the wider check is added NOT VALID.
ALTER TABLE conversation_question_endings
    DROP CONSTRAINT conversation_question_endings_reason_check;
ALTER TABLE conversation_question_endings
    ADD CONSTRAINT conversation_question_endings_reason_check
    CHECK (reason IN (
        'change_raised', 'change_merged', 'thread_done', 'thread_stopped', 'source_gone',
        'ask_cancelled'
    )) NOT VALID;
