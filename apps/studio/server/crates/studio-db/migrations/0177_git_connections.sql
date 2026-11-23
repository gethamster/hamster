-- A member's Git connection: a personal, expiring Git credential Studio issues and checks
-- itself (decision c54d5743). It carries no rights of its own: every Git request runs the
-- member's live project rights, and its ceiling can only lower them. The token is stored
-- only as its SHA-256 hash. It is a separate table from agent_connections, so no MCP route
-- can ever accept a Git token.
CREATE TABLE git_connections (
    id uuid PRIMARY KEY,
    actor_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    label text NOT NULL CHECK (length(label) BETWEEN 1 AND 120),
    ceiling text NOT NULL CHECK (ceiling IN ('read', 'write')),
    issued_by text NOT NULL CHECK (issued_by IN ('browser', 'settings')),
    -- The OAuth client that asked for it; NULL for one made in Settings.
    client_id text,
    token_hash text UNIQUE,
    created_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL,
    last_used_at timestamptz,
    last_used_address text,
    revoked_at timestamptz
);
CREATE INDEX git_connections_actor ON git_connections (actor_id, created_at DESC);

-- The one-time codes of the browser sign-in (OAuth authorization code with PKCE).
CREATE TABLE git_authorization_codes (
    code_hash text PRIMARY KEY,
    connection_id uuid NOT NULL REFERENCES git_connections(id) ON DELETE CASCADE,
    client_id text NOT NULL,
    redirect_uri text NOT NULL,
    code_challenge text NOT NULL,
    expires_at timestamptz NOT NULL DEFAULT now() + interval '5 minutes'
);
CREATE INDEX git_authorization_codes_expiry ON git_authorization_codes (expires_at);

-- Repositories Studio created gain the system-source-threads host rule: Studio checks each
-- one's policy again after it starts (`source::converge_policies`).
UPDATE our_git_repositories SET policy_checked_at = NULL WHERE policy_checked_at IS NOT NULL;
