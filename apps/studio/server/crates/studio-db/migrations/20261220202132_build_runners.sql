-- Pending registrations never confer authority. Only a browser decision creates a runner.
CREATE TABLE build_runner_requests (
    id UUID PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    label TEXT NOT NULL,
    platform TEXT NOT NULL,
    public_key BYTEA NOT NULL,
    challenge BYTEA NOT NULL,
    code TEXT,
    decision TEXT CHECK (decision IN ('approved', 'denied')),
    expires_at TIMESTAMPTZ NOT NULL DEFAULT (now() + INTERVAL '10 minutes')
);
CREATE INDEX build_runner_requests_expiry ON build_runner_requests (expires_at);

CREATE TABLE build_runners (
    id UUID PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    public_key BYTEA NOT NULL,
    label TEXT NOT NULL,
    platform TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'active' CHECK (state IN ('active', 'revoked')),
    approved_by UUID NOT NULL REFERENCES users(id),
    approved_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    revoked_at TIMESTAMPTZ,
    UNIQUE (tenant_id, public_key)
);

CREATE TABLE build_runner_projects (
    runner_id UUID NOT NULL REFERENCES build_runners(id) ON DELETE CASCADE,
    project_id UUID NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    allow_releases BOOLEAN NOT NULL DEFAULT false,
    PRIMARY KEY (runner_id, project_id)
);
