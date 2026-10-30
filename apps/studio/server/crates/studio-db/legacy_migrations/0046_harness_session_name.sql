-- Preserve the recorded session identifiers when adopting Studio-owned transcripts.
ALTER TABLE agent_conversations RENAME COLUMN adam_session_id TO harness_session_id;
