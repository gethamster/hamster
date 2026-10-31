-- Provider-independent identity; application grants remain Studio-owned.
CREATE TABLE external_identities (
 id UUID PRIMARY KEY,
 user_id UUID NOT NULL REFERENCES users(id),
 issuer TEXT NOT NULL,
 subject TEXT NOT NULL,
 recovery BOOLEAN NOT NULL DEFAULT FALSE,
 created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 UNIQUE(issuer,subject), UNIQUE(user_id,issuer)
);
CREATE TABLE identity_invitations (
 id UUID PRIMARY KEY,
 org_id UUID NOT NULL REFERENCES organizations(id),
 issuer TEXT NOT NULL,
 subject TEXT NOT NULL,
 invited_by UUID NOT NULL REFERENCES users(id),
 expires_at TIMESTAMPTZ,
 revoked_at TIMESTAMPTZ,
 UNIQUE(org_id,issuer,subject)
);
ALTER TABLE browser_sessions DROP CONSTRAINT browser_sessions_login_kind_check;
ALTER TABLE browser_sessions ADD CONSTRAINT browser_sessions_login_kind_check CHECK(login_kind IN ('google','smoke','oidc','recovery'));
ALTER TABLE browser_sessions ADD COLUMN identity_id UUID REFERENCES external_identities(id);
ALTER TABLE browser_sessions ADD COLUMN provider_session_id TEXT;
ALTER TABLE browser_sessions ADD COLUMN provider_verified_at TIMESTAMPTZ;
ALTER TABLE browser_sessions ADD COLUMN authentication_time TIMESTAMPTZ;
CREATE TABLE identity_login_flows (
 id_hash TEXT PRIMARY KEY,
 binding_hash TEXT NOT NULL,
 provider_session_id TEXT NOT NULL,
 provider_session_token TEXT NOT NULL,
 auth_request TEXT,
 expires_at TIMESTAMPTZ NOT NULL DEFAULT now()+interval '5 minutes'
);
CREATE TABLE identity_providers (
 id TEXT PRIMARY KEY,
 org_id UUID NOT NULL REFERENCES organizations(id),
 name TEXT NOT NULL,
 created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE OR REPLACE FUNCTION authz_member_valid(org UUID, actor UUID) RETURNS BOOLEAN LANGUAGE SQL STABLE AS $$
 SELECT EXISTS(SELECT 1 FROM memberships m JOIN users u ON u.id=m.user_id WHERE m.org_id=org AND m.user_id=actor AND m.active AND u.active)
$$;
