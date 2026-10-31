-- A bootstrap login exemption belongs only to the organization initialized in that
-- transaction. It must not keep access to an independently invited organization alive.
ALTER TABLE browser_bootstraps ADD COLUMN org_id UUID REFERENCES organizations(id);

-- Prefer the original bootstrap grant provenance. Ambiguous ledgers fail closed rather
-- than choosing an organization arbitrarily.
WITH original AS (
 SELECT subject_id AS user_id, (array_agg(DISTINCT org_id))[1] AS org_id
 FROM authz_grants
 WHERE source='bootstrap' AND subject_type='user' AND resource_id=org_id
 GROUP BY subject_id HAVING count(DISTINCT org_id)=1
)
UPDATE browser_bootstraps b SET org_id=original.org_id
FROM original WHERE original.user_id=b.user_id;

-- The pre-domain bootstrap implementation always initialized the unique 'workspace'
-- organization. If its bootstrap grants were intentionally removed, recognize that
-- canonical root only with an existing membership and registered organization resource.
-- Do not recreate grants or membership, and do not use this fallback for conflicting
-- surviving bootstrap provenance. Unresolved ledgers remain NULL (no exemption).
UPDATE browser_bootstraps b SET org_id=o.id
FROM organizations o JOIN resources r ON r.org_id=o.id AND r.id=o.id AND r.kind='organization'
WHERE b.org_id IS NULL AND o.slug='workspace'
 AND EXISTS(SELECT 1 FROM memberships m WHERE m.org_id=o.id AND m.user_id=b.user_id)
 AND NOT EXISTS(SELECT 1 FROM authz_grants g WHERE g.subject_type='user'
     AND g.subject_id=b.user_id AND g.source='bootstrap' AND g.resource_id=g.org_id);

CREATE OR REPLACE FUNCTION authz_member_valid(org UUID, actor UUID) RETURNS BOOLEAN LANGUAGE SQL STABLE AS $$
 SELECT EXISTS(
 SELECT 1 FROM memberships m JOIN users u ON u.id=m.user_id
 WHERE m.org_id=org AND m.user_id=actor AND m.active AND u.active
 AND (u.google_subject IS NULL OR u.google_subject LIKE 'smoke:%'
 OR EXISTS(SELECT 1 FROM browser_bootstraps b WHERE b.user_id=u.id AND b.org_id=org)
 OR EXISTS(SELECT 1 FROM browser_invitations i WHERE i.google_subject=u.google_subject
     AND i.org_id=org AND i.revoked_at IS NULL AND (i.expires_at IS NULL OR i.expires_at>now())))
 )
$$;
