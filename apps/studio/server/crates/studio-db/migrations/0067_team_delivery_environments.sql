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

-- Thread environments are delivery environments; "minion" is not a schema term.
-- Studio is the only schema owner and ships its renamed queries with this migration.
-- squawk-ignore renaming-table
ALTER TABLE team_minion_environments RENAME TO team_delivery_environments;
-- squawk-ignore renaming-table
ALTER TABLE team_minion_bindings RENAME TO team_delivery_bindings;
-- squawk-ignore renaming-table
ALTER TABLE team_minion_suspensions RENAME TO team_delivery_suspensions;
ALTER TABLE team_delivery_environments RENAME CONSTRAINT team_minion_environments_pkey TO team_delivery_environments_pkey;
ALTER TABLE team_delivery_environments RENAME CONSTRAINT team_minion_environments_generation_check TO team_delivery_environments_generation_check;
ALTER TABLE team_delivery_environments RENAME CONSTRAINT team_minion_environments_provider_check TO team_delivery_environments_provider_check;
ALTER TABLE team_delivery_environments RENAME CONSTRAINT team_minion_environments_thread_id_fkey TO team_delivery_environments_thread_id_fkey;
ALTER TABLE team_delivery_bindings RENAME CONSTRAINT team_minion_bindings_pkey TO team_delivery_bindings_pkey;
ALTER TABLE team_delivery_bindings RENAME CONSTRAINT team_minion_bindings_generation_check TO team_delivery_bindings_generation_check;
ALTER TABLE team_delivery_bindings RENAME CONSTRAINT team_minion_bindings_state_check TO team_delivery_bindings_state_check;
ALTER TABLE team_delivery_bindings RENAME CONSTRAINT team_minion_bindings_thread_id_fkey TO team_delivery_bindings_thread_id_fkey;
ALTER TABLE team_delivery_bindings RENAME CONSTRAINT team_minion_bindings_thread_id_generation_key TO team_delivery_bindings_thread_id_generation_key;
ALTER TABLE team_delivery_suspensions RENAME CONSTRAINT team_minion_suspensions_pkey TO team_delivery_suspensions_pkey;
ALTER TABLE team_delivery_suspensions RENAME CONSTRAINT team_minion_suspensions_binding_id_fkey TO team_delivery_suspensions_binding_id_fkey;
ALTER TABLE team_delivery_suspensions RENAME CONSTRAINT team_minion_suspensions_thread_id_fkey TO team_delivery_suspensions_thread_id_fkey;
ALTER INDEX team_minion_one_active RENAME TO team_delivery_one_active;

-- A finished thread's environment is deleted by its owner and then retired.
ALTER TABLE team_delivery_environments DROP CONSTRAINT team_minion_environments_phase_check;
ALTER TABLE team_delivery_environments ADD CONSTRAINT team_delivery_environments_phase_check
    CHECK (phase = ANY (ARRAY['requested', 'starting', 'active', 'suspend_requested', 'quiesced',
        'suspending', 'suspended', 'lost', 'retired'])) NOT VALID;
