-- Each replacement or in-place restart of a thread environment (ADR 0010
-- recovery): what the lost generation could have taken with it, and when the
-- recovered work was reconciled. The capture window is the time between the
-- last code checkpoint and the loss while a coding session was writing; NULL
-- means it could not be measured, which does not meet the bound. Checkpoints
-- are pruned, so checkpoint_id is a record, not a reference.
CREATE TABLE team_delivery_recoveries (
  thread_id uuid NOT NULL REFERENCES team_delivery_environments(thread_id) ON DELETE CASCADE,
  generation bigint NOT NULL CHECK (generation > 0),
  lost_generation bigint NOT NULL CHECK (lost_generation >= 0),
  lost_sandbox_id text,
  sandbox_id text NOT NULL,
  restarted boolean NOT NULL,
  lost_reason text,
  lost_at timestamptz NOT NULL,
  recovered_at timestamptz NOT NULL DEFAULT now(),
  checkpoint_id uuid,
  checkpoint_saved_at timestamptz,
  capture_window_seconds bigint CHECK (capture_window_seconds >= 0),
  capture_bound_seconds bigint NOT NULL CHECK (capture_bound_seconds > 0),
  within_bound boolean NOT NULL,
  -- When a completion first cited a passing validation run recorded in this
  -- generation or later.
  reconciled_at timestamptz,
  PRIMARY KEY (thread_id, generation),
  CHECK (within_bound = (capture_window_seconds IS NOT NULL AND capture_window_seconds <= capture_bound_seconds))
);
