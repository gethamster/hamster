-- A long-lasting team-model failure can switch one request onto an existing
-- personal API-key connection. The buttons reuse chat_prompts.

ALTER TABLE chat_prompts DROP CONSTRAINT chat_prompts_kind_check;
ALTER TABLE chat_prompts ADD CONSTRAINT chat_prompts_kind_check
    CHECK (kind IN (
        'thread_question', 'discovery_input', 'message', 'proposal', 'review',
        'approval', 'comment_mention', 'overflow', 'relink', 'notice', 'test',
        'model_fallback'
    )) NOT VALID;
