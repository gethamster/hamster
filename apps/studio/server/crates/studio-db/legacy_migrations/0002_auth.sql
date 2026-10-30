-- Adapted from Adam browser authentication; only opaque hashes are persisted.
CREATE TABLE browser_logins (
    state_hash TEXT PRIMARY KEY,
    binding_hash TEXT NOT NULL,
    nonce TEXT NOT NULL,
    verifier TEXT NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX browser_logins_created ON browser_logins(created_at);
CREATE TABLE browser_sessions (
    id UUID PRIMARY KEY,
    user_id UUID NOT NULL REFERENCES users(id),
    session_hash TEXT UNIQUE NOT NULL,
    csrf_token TEXT NOT NULL,
    login_kind TEXT NOT NULL CHECK (login_kind IN ('google','smoke')),
    expires_at TIMESTAMPTZ NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX browser_sessions_user ON browser_sessions(user_id);
CREATE INDEX browser_sessions_expiry ON browser_sessions(expires_at);
CREATE TABLE browser_invitations (
    id UUID PRIMARY KEY,
    google_subject TEXT NOT NULL,
    org_id UUID NOT NULL REFERENCES organizations(id),
    name TEXT,
    email TEXT,
    expires_at TIMESTAMPTZ,
    revoked_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (google_subject,org_id)
);
-- Explicit configuration can initialize a subject once; later logins never restore removed grants.
CREATE TABLE browser_bootstraps (
    user_id UUID PRIMARY KEY REFERENCES users(id),
    initialized_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
