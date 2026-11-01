-- Identity is keyed by issuer and subject, never by an email address.
CREATE TABLE federation_identities (
 id UUID PRIMARY KEY,
 provider TEXT NOT NULL,
 issuer TEXT NOT NULL,
 subject TEXT NOT NULL,
 user_id UUID NOT NULL REFERENCES users(id),
 active BOOLEAN NOT NULL DEFAULT TRUE,
 UNIQUE(provider,issuer,subject)
);
INSERT INTO federation_identities(id,provider,issuer,subject,user_id)
 SELECT id,'google','https://accounts.google.com',google_subject,id FROM users
 WHERE google_subject IS NOT NULL AND google_subject NOT LIKE 'smoke:%';
CREATE TABLE federation_invitations (
 provider TEXT NOT NULL,
 issuer TEXT NOT NULL,
 subject TEXT NOT NULL,
 org_id UUID NOT NULL REFERENCES organizations(id),
 administrator BOOLEAN NOT NULL DEFAULT FALSE,
 accepted_by UUID REFERENCES users(id),
 revoked_at TIMESTAMPTZ,
 PRIMARY KEY(provider,issuer,subject,org_id)
);
CREATE TABLE federation_grants (
 identity_id UUID NOT NULL REFERENCES federation_identities(id),
 org_id UUID NOT NULL REFERENCES organizations(id),
 active BOOLEAN NOT NULL DEFAULT TRUE,
 PRIMARY KEY(identity_id,org_id)
);
CREATE TABLE federation_logins (
 state_hash TEXT PRIMARY KEY,
 binding_hash TEXT NOT NULL,
 provider TEXT NOT NULL,
 issuer TEXT NOT NULL,
 nonce TEXT NOT NULL,
 verifier TEXT NOT NULL,
 continuation UUID,
 expires_at TIMESTAMPTZ NOT NULL DEFAULT now()+interval '10 minutes',
 created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
ALTER TABLE browser_sessions DROP CONSTRAINT browser_sessions_login_kind_check;
ALTER TABLE browser_sessions ADD CONSTRAINT browser_sessions_login_kind_check CHECK(login_kind IN ('google','smoke','federation','tenant','oidc','recovery'));
ALTER TABLE browser_sessions ADD COLUMN federation_identity UUID REFERENCES federation_identities(id);
CREATE TABLE federation_tenants (
 tenant_id TEXT PRIMARY KEY,
 org_id UUID NOT NULL REFERENCES organizations(id),
 origin TEXT NOT NULL UNIQUE,
 token_hash TEXT NOT NULL UNIQUE,
 active BOOLEAN NOT NULL DEFAULT TRUE
);
CREATE TABLE federation_handoffs (
 id UUID PRIMARY KEY,
 tenant_id TEXT NOT NULL REFERENCES federation_tenants(tenant_id),
 binding_hash TEXT NOT NULL,
 code_hash TEXT UNIQUE,
 session_id UUID REFERENCES browser_sessions(id) ON DELETE CASCADE,
 user_id UUID REFERENCES users(id),
 expires_at TIMESTAMPTZ NOT NULL DEFAULT now()+interval '5 minutes',
 code_expires_at TIMESTAMPTZ
);
CREATE INDEX federation_handoffs_expiry ON federation_handoffs(expires_at);
CREATE TABLE federation_tenant_sessions (
 session_id UUID PRIMARY KEY REFERENCES browser_sessions(id) ON DELETE CASCADE,
 upstream_session_id UUID NOT NULL,
 tenant_id TEXT NOT NULL
);

-- A session for one organization cannot keep a revoked federation grant in
-- another organization alive. Preserve legacy Google and non-federated users.
CREATE OR REPLACE FUNCTION authz_member_valid(org UUID, actor UUID) RETURNS BOOLEAN LANGUAGE SQL STABLE AS $$
 SELECT EXISTS(
 SELECT 1 FROM memberships m JOIN users u ON u.id=m.user_id
 WHERE m.org_id=org AND m.user_id=actor AND m.active AND u.active AND (
   (NOT EXISTS(SELECT 1 FROM federation_identities i WHERE i.user_id=u.id)
     AND (u.google_subject IS NULL OR u.google_subject LIKE 'smoke:%'
       OR EXISTS(SELECT 1 FROM browser_bootstraps b WHERE b.user_id=u.id AND b.org_id=org)
       OR EXISTS(SELECT 1 FROM browser_invitations b WHERE b.google_subject=u.google_subject AND b.org_id=org AND b.revoked_at IS NULL AND (b.expires_at IS NULL OR b.expires_at>now()))))
   OR EXISTS(SELECT 1 FROM federation_identities i WHERE i.user_id=u.id AND i.active AND (
     EXISTS(SELECT 1 FROM browser_bootstraps b WHERE b.user_id=u.id AND b.org_id=org)
     OR (i.provider='google' AND i.issuer='https://accounts.google.com' AND EXISTS(SELECT 1 FROM browser_invitations b WHERE b.google_subject=i.subject AND b.org_id=org AND b.revoked_at IS NULL AND (b.expires_at IS NULL OR b.expires_at>now())))
     OR EXISTS(SELECT 1 FROM federation_grants g JOIN federation_invitations n ON n.provider=i.provider AND n.issuer=i.issuer AND n.subject=i.subject AND n.org_id=g.org_id WHERE g.identity_id=i.id AND g.org_id=org AND g.active AND n.revoked_at IS NULL)
   ))
 ))
$$;
