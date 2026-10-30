-- ADR 0007: the team knowledge workspace sleeps when idle and wakes on demand.
-- Draft trees are checkpointed per Chief conversation, so stopping compute
-- loses nothing; System records state while the workspace sleeps.
ALTER TABLE team_workspaces DROP CONSTRAINT team_workspaces_phase_check;
ALTER TABLE team_workspaces ADD CONSTRAINT team_workspaces_phase_check
    CHECK (phase IN ('requested','starting','active','idle','stopping','suspended','lost'));
ALTER TABLE team_workspaces
    ADD COLUMN last_activity_at timestamptz NOT NULL DEFAULT now(),
    ADD COLUMN wake_requested_at timestamptz,
    ADD COLUMN suspended_at timestamptz;
CREATE INDEX knowledge_draft_tree_latest ON knowledge_draft_checkpoints(project_id, conversation_id, created_at DESC);
