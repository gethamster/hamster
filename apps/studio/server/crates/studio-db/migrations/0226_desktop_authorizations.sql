CREATE TABLE desktop_authorizations (
    state text PRIMARY KEY,
    binding_hash text NOT NULL UNIQUE,
    redirect_uri text NOT NULL,
    code_challenge text NOT NULL,
    expires_at timestamptz NOT NULL,
    code_hash text UNIQUE,
    code_expires_at timestamptz,
    browser_session_id uuid REFERENCES browser_sessions(id) ON DELETE SET NULL,
    used_at timestamptz
);

CREATE INDEX desktop_authorizations_expiry ON desktop_authorizations (expires_at);
CREATE INDEX desktop_authorizations_browser_session ON desktop_authorizations (browser_session_id)
    WHERE browser_session_id IS NOT NULL;
