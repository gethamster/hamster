-- A follow-up's hold on its conversation while it starts (`chief::continuation`): two
-- follow-ups with different keys must not both find the conversation idle and both start a
-- turn. `continuing_operation` names the holder; the hold ends at `continuing_until` if its
-- holder never releases it. Nullable with no default: no backfill and no table rewrite, and a
-- Studio release without the hold ignores both columns.
ALTER TABLE agent_conversations
    ADD COLUMN IF NOT EXISTS continuing_operation text,
    ADD COLUMN IF NOT EXISTS continuing_until timestamp with time zone;
