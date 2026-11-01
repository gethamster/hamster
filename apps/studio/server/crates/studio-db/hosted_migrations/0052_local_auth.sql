-- Independent local credentials are never derived from an external identity.
-- Brought from main's 0034_local_auth onto the squashed baseline;
-- 0007 validates the login-kind constraint added here.
CREATE TABLE local_credentials (
 user_id UUID PRIMARY KEY REFERENCES users(id),
 username TEXT NOT NULL UNIQUE CHECK(username ~ '^[a-z0-9][a-z0-9._-]{2,63}$'),
 password_hash TEXT NOT NULL,
 active BOOLEAN NOT NULL DEFAULT TRUE,
 created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE TABLE local_auth_grants (
 user_id UUID NOT NULL REFERENCES local_credentials(user_id),
 org_id UUID NOT NULL REFERENCES organizations(id),
 active BOOLEAN NOT NULL DEFAULT TRUE,
 PRIMARY KEY(user_id,org_id)
);
CREATE TABLE local_auth_attempts (
 username_hash TEXT PRIMARY KEY,
 attempts BIGINT NOT NULL DEFAULT 1,
 window_start TIMESTAMPTZ NOT NULL DEFAULT now()
);
ALTER TABLE browser_sessions DROP CONSTRAINT browser_sessions_login_kind_check;
ALTER TABLE browser_sessions ADD CONSTRAINT browser_sessions_login_kind_check CHECK(login_kind IN ('google','smoke','federation','tenant','oidc','recovery','local')) NOT VALID;

-- Linking an optional provider does not make local membership depend on it.
CREATE OR REPLACE FUNCTION authz_member_valid(org UUID, actor UUID) RETURNS BOOLEAN LANGUAGE SQL STABLE AS $$
 SELECT EXISTS(
 SELECT 1 FROM memberships m JOIN users u ON u.id=m.user_id
 WHERE m.org_id=org AND m.user_id=actor AND m.active AND u.active AND (
   EXISTS(SELECT 1 FROM local_credentials c JOIN local_auth_grants g ON g.user_id=c.user_id WHERE c.user_id=u.id AND c.active AND g.org_id=org AND g.active)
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
