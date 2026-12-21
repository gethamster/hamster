-- Personal-key fallback and one admin DM per team-model outage reuse existing
-- tables. The only schema changes are a wider chat_prompts kind check and one
-- nullable timestamp that records the admin DM.

ALTER TABLE chat_prompts DROP CONSTRAINT chat_prompts_kind_check;
ALTER TABLE chat_prompts ADD CONSTRAINT chat_prompts_kind_check
    CHECK (kind IN (
        'thread_question', 'discovery_input', 'message', 'proposal', 'review',
        'approval', 'comment_mention', 'overflow', 'relink', 'notice', 'test',
        'model_fallback'
    )) NOT VALID;

ALTER TABLE organizations
    ADD COLUMN model_outage_notified_at timestamp with time zone;
