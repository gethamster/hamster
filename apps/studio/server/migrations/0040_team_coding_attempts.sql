-- Coding-session execution records reported by a thread minion's supervisor.
-- One row per attempt; native session identity is immutable once observed.
CREATE TABLE team_coding_attempts (
    thread_id uuid NOT NULL REFERENCES team_minion_environments(thread_id),
    attempt_id text NOT NULL,
    harness text NOT NULL CHECK (harness IN ('claude','codex')),
    native_session_id text,
    turn integer NOT NULL CHECK (turn > 0),
    state text NOT NULL,
    generation bigint NOT NULL,
    exit_code integer,
    cancelled boolean NOT NULL DEFAULT false,
    member_id uuid NOT NULL REFERENCES users(id),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (thread_id, attempt_id)
);
CREATE TABLE team_coding_operations (
    thread_id uuid NOT NULL,
    operation_id text NOT NULL,
    attempt_id text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (thread_id, operation_id),
    FOREIGN KEY (thread_id, attempt_id) REFERENCES team_coding_attempts(thread_id, attempt_id)
);

-- A provider can lose a sandbox outside System (operator cleanup, host loss).
-- `lost` keeps the logical work and records; recovery is explicit, never implied.
ALTER TABLE team_minion_environments DROP CONSTRAINT team_minion_environments_phase_check;
ALTER TABLE team_minion_environments ADD CONSTRAINT team_minion_environments_phase_check CHECK (phase IN
    ('requested','starting','active','suspend_requested','quiesced','suspending','suspended','lost'));
ALTER TABLE team_minion_environments ADD COLUMN lost_reason text;
