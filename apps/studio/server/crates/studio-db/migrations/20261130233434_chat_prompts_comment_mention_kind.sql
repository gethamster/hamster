-- An explicit thread comment mention is its own prompt kind ('comment_mention'):
-- a reply posts one comment on the thread. No stored row can already have that
-- kind (the previous check rejected it), so the wider check is added NOT VALID
-- and already holds for every existing row.
ALTER TABLE chat_prompts DROP CONSTRAINT chat_prompts_kind_check;
ALTER TABLE chat_prompts ADD CONSTRAINT chat_prompts_kind_check
    CHECK (kind IN (
        'thread_question', 'discovery_input', 'message', 'proposal', 'review',
        'approval', 'comment_mention', 'overflow', 'relink', 'notice', 'test'
    )) NOT VALID;
