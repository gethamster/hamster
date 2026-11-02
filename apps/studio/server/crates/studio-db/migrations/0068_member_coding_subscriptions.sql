-- Members' own coding subscriptions (ADR 0006). The Claude token lives only in
-- the tenant's OpenShell gateway; Studio records that it was saved. A Codex
-- sign-in waits here only until the lifecycle owner collects it into its
-- private store, then the stored value is cleared.
CREATE TABLE member_coding_subscriptions (
    user_id uuid PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    claude_saved_at timestamptz,
    codex_saved_at timestamptz,
    codex_revision bigint NOT NULL DEFAULT 0 CHECK (codex_revision >= 0),
    codex_handoff text CHECK (codex_handoff IS NULL OR length(codex_handoff) <= 32768)
);

-- A finished thread's environment is deleted by its owner and then retired.
ALTER TABLE team_minion_environments DROP CONSTRAINT team_minion_environments_phase_check;
ALTER TABLE team_minion_environments ADD CONSTRAINT team_minion_environments_phase_check
    CHECK (phase = ANY (ARRAY['requested', 'starting', 'active', 'suspend_requested', 'quiesced',
        'suspending', 'suspended', 'lost', 'retired'])) NOT VALID;
