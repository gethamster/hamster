-- A spool for an existing Releases assignment. Only Releases can advance expires_at.
CREATE TABLE build_runner_jobs (
    operation_id uuid PRIMARY KEY,
    runner_id uuid NOT NULL,
    project_id uuid NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    build_id text NOT NULL,
    binding text NOT NULL,
    source_commit text NOT NULL,
    expires_at timestamptz NOT NULL,
    contacted_at timestamptz NOT NULL DEFAULT now(),
    job jsonb NOT NULL,
    signing_key text NOT NULL,
    ready boolean NOT NULL DEFAULT false,
    executor uuid,
    result jsonb,
    finished boolean NOT NULL DEFAULT false,
    cancelled boolean NOT NULL DEFAULT false
);
CREATE INDEX build_runner_jobs_runner ON build_runner_jobs (runner_id);
CREATE INDEX build_runner_jobs_expiry ON build_runner_jobs (expires_at);
CREATE TABLE build_runner_chunks (
    operation_id uuid NOT NULL REFERENCES build_runner_jobs(operation_id) ON DELETE CASCADE,
    output boolean NOT NULL,
    sha384 text NOT NULL,
    byte_offset bigint NOT NULL,
    data bytea NOT NULL CHECK (octet_length(data) BETWEEN 1 AND 524288),
    PRIMARY KEY (operation_id, output, sha384, byte_offset)
);
