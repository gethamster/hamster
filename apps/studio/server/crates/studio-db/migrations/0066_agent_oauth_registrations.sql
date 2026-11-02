-- MCP clients that registered themselves (RFC 7591). Registering grants nothing: every
-- connection still needs a signed-in member's consent to one project.
CREATE TABLE agent_oauth_registrations (
    client_id text PRIMARY KEY CHECK (client_id ~ '^dcr_[A-Za-z0-9_-]{43}$'),
    name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 100),
    redirect_uris text[] NOT NULL CHECK (cardinality(redirect_uris) BETWEEN 1 AND 10),
    created_at timestamptz NOT NULL DEFAULT now(),
    last_used_at timestamptz,
    expires_at timestamptz NOT NULL
);
CREATE INDEX agent_oauth_registrations_expiry ON agent_oauth_registrations(expires_at);

-- Where a browser sign-in returns afterwards, such as an agent's pending consent page.
-- Studio writes only its own validated paths here.
ALTER TABLE browser_logins ADD COLUMN return_path text;
