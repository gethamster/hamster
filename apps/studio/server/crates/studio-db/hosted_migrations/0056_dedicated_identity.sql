-- The hosted history already owns external identities, invitations, provider flows,
-- and session bindings. Retain their rows and add only the missing authority schema.
ALTER TABLE browser_sessions DROP CONSTRAINT browser_sessions_login_kind_check;
ALTER TABLE browser_sessions ADD CONSTRAINT browser_sessions_login_kind_check CHECK(login_kind IN ('google','smoke','federation','tenant','local','oidc','recovery')) NOT VALID;

-- Installation authority is explicit; organization roles do not confer it.
CREATE TABLE identity_administrators (
 identity_id UUID PRIMARY KEY REFERENCES external_identities(id),
 created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE TABLE identity_enrollment_flows (
 id_hash TEXT PRIMARY KEY,
 session_id UUID NOT NULL REFERENCES browser_sessions(id) ON DELETE CASCADE,
 subject TEXT NOT NULL,
 kind TEXT NOT NULL CHECK(kind IN ('passkey','totp')),
 provider_id TEXT,
 expires_at TIMESTAMPTZ NOT NULL DEFAULT now()+interval '5 minutes'
);

CREATE TABLE identity_migration_plans (
 id_hash TEXT PRIMARY KEY,
 session_id UUID NOT NULL REFERENCES browser_sessions(id) ON DELETE CASCADE,
 user_id UUID NOT NULL REFERENCES users(id),
 org_id UUID NOT NULL REFERENCES organizations(id),
 credential_fingerprint TEXT NOT NULL,
 issuer TEXT NOT NULL,
 action TEXT NOT NULL CHECK(action IN ('import','bind')),
 subject TEXT NOT NULL,
 recovery BOOLEAN NOT NULL DEFAULT FALSE,
 expires_at TIMESTAMPTZ NOT NULL DEFAULT now()+interval '5 minutes'
);

CREATE OR REPLACE FUNCTION authz_member_valid(org UUID, actor UUID) RETURNS BOOLEAN LANGUAGE SQL STABLE AS $$
 SELECT EXISTS(
 SELECT 1 FROM memberships m JOIN users u ON u.id=m.user_id
 WHERE m.org_id=org AND m.user_id=actor AND m.active AND u.active AND (
   EXISTS(SELECT 1 FROM external_identities e WHERE e.user_id=u.id)
   OR EXISTS(SELECT 1 FROM local_credentials c JOIN local_auth_grants g ON g.user_id=c.user_id WHERE c.user_id=u.id AND c.active AND g.org_id=org AND g.active)
   OR (NOT EXISTS(SELECT 1 FROM federation_identities i WHERE i.user_id=u.id) AND (
     (NOT EXISTS(SELECT 1 FROM local_credentials c WHERE c.user_id=u.id)
       AND (u.google_subject IS NULL OR u.google_subject LIKE 'smoke:%'))
     OR (u.google_subject IS NOT NULL AND u.google_subject NOT LIKE 'smoke:%' AND (
       EXISTS(SELECT 1 FROM browser_bootstraps b WHERE b.user_id=u.id AND b.org_id=org)
       OR EXISTS(SELECT 1 FROM browser_invitations b WHERE b.google_subject=u.google_subject AND b.org_id=org AND b.revoked_at IS NULL AND (b.expires_at IS NULL OR b.expires_at>now()))))))
   OR EXISTS(SELECT 1 FROM federation_identities i WHERE i.user_id=u.id AND i.active AND (
     EXISTS(SELECT 1 FROM browser_bootstraps b WHERE b.user_id=u.id AND b.org_id=org)
     OR (i.provider='google' AND i.issuer='https://accounts.google.com' AND EXISTS(SELECT 1 FROM browser_invitations b WHERE b.google_subject=i.subject AND b.org_id=org AND b.revoked_at IS NULL AND (b.expires_at IS NULL OR b.expires_at>now())))
     OR EXISTS(SELECT 1 FROM federation_grants g JOIN federation_invitations n ON n.provider=i.provider AND n.issuer=i.issuer AND n.subject=i.subject AND n.org_id=g.org_id WHERE g.identity_id=i.id AND g.org_id=org AND g.active AND n.revoked_at IS NULL)
   ))
 ))
$$;
