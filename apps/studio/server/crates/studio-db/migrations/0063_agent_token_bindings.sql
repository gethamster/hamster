-- Stable principals identify agents; token grants authorize one execution generation.
CREATE TABLE agent_token_bindings (
    token_sha256 text NOT NULL CHECK (token_sha256 ~ '^[0-9a-f]{64}$'),
    agent_principal_id uuid NOT NULL REFERENCES agent_principals(id),
    binding_id uuid NOT NULL,
    generation bigint NOT NULL CHECK (generation > 0),
    expires_at timestamptz NOT NULL,
    PRIMARY KEY (token_sha256, binding_id)
);
CREATE INDEX agent_token_bindings_expiry ON agent_token_bindings(expires_at);
