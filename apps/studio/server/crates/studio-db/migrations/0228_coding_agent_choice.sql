-- Which coding agent delivery uses (Claude Code, Codex or Cursor), wire values "claude" |
-- "codex" | "cursor". NULL means automatic: the agent's fixed order.
-- The member's preference, a thread's explicit choice and the choice a Discovery ask
-- (a Chief conversation) carries to the thread it starts.
-- NOT VALID: every existing row is NULL and satisfies the checks.
ALTER TABLE users ADD COLUMN preferred_coding_agent text;
ALTER TABLE users ADD CONSTRAINT users_preferred_coding_agent_check
  CHECK (preferred_coding_agent IN ('claude','codex','cursor')) NOT VALID;
ALTER TABLE team_work ADD COLUMN coding_agent text;
ALTER TABLE team_work ADD CONSTRAINT team_work_coding_agent_check
  CHECK (coding_agent IN ('claude','codex','cursor')) NOT VALID;
ALTER TABLE agent_conversations ADD COLUMN coding_agent text;
ALTER TABLE agent_conversations ADD CONSTRAINT agent_conversations_coding_agent_check
  CHECK (coding_agent IN ('claude','codex','cursor')) NOT VALID;
