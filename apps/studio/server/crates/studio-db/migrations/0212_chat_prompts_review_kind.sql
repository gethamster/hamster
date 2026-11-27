-- A document review request is its own prompt kind ('review'): a reply posts one
-- comment. Migration 0205 lists every other kind the code inserts and leaves
-- 'review' out, so those inserts fail. No stored row can already have that kind
-- (the previous check rejected it), so the wider check is added NOT VALID and
-- already holds for every existing row.
ALTER TABLE chat_prompts DROP CONSTRAINT chat_prompts_kind_check;
ALTER TABLE chat_prompts ADD CONSTRAINT chat_prompts_kind_check
    CHECK (kind IN (
        'thread_question', 'discovery_input', 'message', 'proposal', 'review',
        'approval', 'overflow', 'relink', 'notice', 'test'
    )) NOT VALID;
