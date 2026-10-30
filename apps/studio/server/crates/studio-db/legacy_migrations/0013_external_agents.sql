-- Foundry owns external-agent authority; Adam receives no browser credentials.
CREATE TABLE agent_connections (
    id UUID PRIMARY KEY,
    actor_id UUID NOT NULL REFERENCES users(id),
    org_id UUID NOT NULL REFERENCES organizations(id),
    project_id UUID NOT NULL,
    client_id TEXT NOT NULL,
    label TEXT NOT NULL,
    token_hash TEXT UNIQUE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    expires_at TIMESTAMPTZ NOT NULL,
    last_used_at TIMESTAMPTZ,
    revoked_at TIMESTAMPTZ,
    FOREIGN KEY(org_id,project_id) REFERENCES projects(org_id,id)
);
CREATE INDEX agent_connections_actor ON agent_connections(actor_id,created_at DESC);
CREATE TABLE agent_authorization_codes (
    code_hash TEXT PRIMARY KEY,
    connection_id UUID NOT NULL REFERENCES agent_connections(id) ON DELETE CASCADE,
    client_id TEXT NOT NULL,
    redirect_uri TEXT NOT NULL,
    resource TEXT NOT NULL,
    code_challenge TEXT NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL DEFAULT now()+interval '5 minutes'
);
CREATE INDEX agent_authorization_codes_expiry ON agent_authorization_codes(expires_at);
