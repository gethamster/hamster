-- A Discovery ask with a model call still open is never failed for silence
-- (`chief::liveness`), and the events sweep wakes when such a call's permit expires.
-- Both look up a conversation's unfinished permits on every read; this partial index
-- keeps that a probe. Unfinished permits are a small share of the table (about 200 of
-- 16,000 on Foundry on 2026-12-03), so the build is short.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX model_call_permits_open_by_conversation
    ON model_call_permits (conversation_id, deadline)
    WHERE completion IS NULL;
