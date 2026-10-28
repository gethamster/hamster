-- ADR 0005 thread placement: provider lifecycle, per-generation scoped keys and
-- suspension receipts. Keys are derived from the service secret and never stored.
CREATE TABLE team_minion_environments (
    thread_id uuid PRIMARY KEY REFERENCES team_work(thread_id),
    provider text NOT NULL CHECK (provider = 'openshell'),
    phase text NOT NULL DEFAULT 'requested' CHECK (phase IN
        ('requested','starting','active','suspend_requested','quiesced','suspending','suspended')),
    generation bigint NOT NULL DEFAULT 0 CHECK (generation >= 0),
    sandbox_id text,
    sandbox_name text,
    route_url text,
    wake_requested_at timestamptz,
    updated_at timestamptz NOT NULL DEFAULT now()
);
CREATE TABLE team_minion_bindings (
    id uuid PRIMARY KEY,
    thread_id uuid NOT NULL REFERENCES team_minion_environments(thread_id),
    generation bigint NOT NULL CHECK (generation > 0),
    sandbox_id text NOT NULL,
    sandbox_name text NOT NULL,
    route_url text NOT NULL,
    state text NOT NULL DEFAULT 'active' CHECK (state IN ('active','revoked')),
    created_at timestamptz NOT NULL DEFAULT now(),
    revoked_at timestamptz,
    revoke_reason text,
    UNIQUE(thread_id, generation)
);
CREATE UNIQUE INDEX team_minion_one_active ON team_minion_bindings(thread_id) WHERE state = 'active';
CREATE TABLE team_minion_suspensions (
    thread_id uuid NOT NULL REFERENCES team_minion_environments(thread_id),
    generation bigint NOT NULL,
    binding_id uuid NOT NULL REFERENCES team_minion_bindings(id),
    operation_id text NOT NULL,
    draft_checkpoint text NOT NULL,
    requested_at timestamptz NOT NULL DEFAULT now(),
    acknowledged_at timestamptz,
    stopped_at timestamptz,
    PRIMARY KEY(thread_id, generation)
);
