-- MCP Events verification cache: a callback that echoed a challenge for one agent connection
-- (grant) is not challenged again for the same URL while that proof is recent and the
-- secret is unchanged. It ends with the connection, as its subscriptions do.
CREATE TABLE mcp_event_verifications (
    grant_id uuid NOT NULL REFERENCES agent_connections(id) ON DELETE CASCADE,
    url text NOT NULL CHECK (char_length(url) <= 2048),
    -- Hex SHA-256 of the `whsec_` secret the challenge was signed with.
    secret_sha256 text NOT NULL CHECK (secret_sha256 ~ '^[0-9a-f]{64}$'),
    verified_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (grant_id, url)
);

-- A refresh that replaces a subscription's secret keeps the one it replaced, so deliveries
-- are signed with both for a short window after `rotated_at`.
ALTER TABLE mcp_event_subscriptions
    ADD COLUMN previous_secret text,
    ADD COLUMN rotated_at timestamptz;
-- Existing rows have no previous secret, so the check holds for them.
ALTER TABLE mcp_event_subscriptions
    ADD CONSTRAINT mcp_event_subscriptions_previous_secret_check CHECK (previous_secret ~ '^whsec_' AND char_length(previous_secret) <= 128) NOT VALID;
