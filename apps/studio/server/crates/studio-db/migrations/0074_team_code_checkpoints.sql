-- Code checkpoints of a thread environment's repositories. The thread minion
-- uploads one archive (git bundles plus a working-tree snapshot per repository)
-- in parts; content lives in object storage and these rows are its receipts. A
-- replacement sandbox restores the latest checkpoint taken in another sandbox,
-- so work survives the loss of the sandbox it was done in.
CREATE TABLE team_code_checkpoint_parts (
  thread_id uuid NOT NULL REFERENCES team_delivery_environments(thread_id) ON DELETE CASCADE,
  digest text NOT NULL CHECK (digest ~ '^[0-9a-f]{64}$'),
  part bigint NOT NULL CHECK (part >= 0 AND part < 16),
  sha256 text NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
  size bigint NOT NULL CHECK (size > 0 AND size <= 1048576),
  object jsonb NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (thread_id, digest, part)
);

CREATE TABLE team_code_checkpoints (
  id uuid PRIMARY KEY,
  thread_id uuid NOT NULL REFERENCES team_delivery_environments(thread_id) ON DELETE CASCADE,
  digest text NOT NULL CHECK (digest ~ '^[0-9a-f]{64}$'),
  size bigint NOT NULL CHECK (size > 0 AND size <= 16777216),
  parts bigint NOT NULL CHECK (parts BETWEEN 1 AND 16),
  generation bigint NOT NULL CHECK (generation > 0),
  -- The sandbox the work was captured in, as System recorded it for the binding.
  sandbox_id text NOT NULL,
  repositories jsonb NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  UNIQUE (thread_id, digest)
);

CREATE INDEX team_code_checkpoints_latest ON team_code_checkpoints(thread_id, created_at DESC);
