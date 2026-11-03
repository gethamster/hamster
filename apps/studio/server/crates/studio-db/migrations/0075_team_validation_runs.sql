-- Validation commands the thread environment's runtime actually executed. A
-- Delivery completion cites these by operation ID instead of describing its own
-- validation, so "validated" means a recorded command, exit code, code revision
-- and environment. A missing toolchain is recorded without running anything.
CREATE TABLE team_validation_runs (
  thread_id uuid NOT NULL REFERENCES team_delivery_environments(thread_id),
  operation_id text NOT NULL,
  generation bigint NOT NULL,
  member_id uuid NOT NULL REFERENCES users(id),
  command jsonb NOT NULL,
  exit_code bigint,
  missing_toolchain text,
  revisions jsonb NOT NULL,
  environment jsonb NOT NULL,
  output_tail text NOT NULL DEFAULT '',
  started_at timestamptz NOT NULL,
  finished_at timestamptz NOT NULL,
  recorded_at timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (thread_id, operation_id),
  CHECK (jsonb_typeof(command) = 'array' AND jsonb_array_length(command) > 0),
  CHECK (jsonb_typeof(revisions) = 'object'),
  CHECK (missing_toolchain IS NULL OR exit_code IS NULL)
);
