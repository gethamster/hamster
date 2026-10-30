-- Expand first: retain the legacy column and its values for recovery.
-- The explicit migration runs with writers quiesced and a bounded lock timeout.
ALTER TABLE agent_conversations ADD COLUMN harness_session_id TEXT;
UPDATE agent_conversations SET harness_session_id=adam_session_id
WHERE adam_session_id IS NOT NULL;
