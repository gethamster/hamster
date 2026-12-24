-- A question whose saved answer can never be sent, for example because the connection it was given
-- over was revoked, ends ('answer_not_sent'), so that a message carries the conversation on. Every
-- existing row has one of the earlier reasons, so the wider check is added NOT VALID.
ALTER TABLE conversation_question_endings
    DROP CONSTRAINT conversation_question_endings_reason_check;
ALTER TABLE conversation_question_endings
    ADD CONSTRAINT conversation_question_endings_reason_check
    CHECK (reason IN (
        'change_raised', 'change_merged', 'thread_done', 'thread_stopped', 'source_gone',
        'ask_cancelled', 'answer_not_sent'
    )) NOT VALID;
