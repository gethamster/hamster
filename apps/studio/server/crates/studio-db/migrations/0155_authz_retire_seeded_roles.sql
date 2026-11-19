-- Retire the eight earlier built-in roles (contract step after 0154). Every organization now
-- offers three default roles, the access tiers Read only, Contributor and Admin, plus the
-- custom roles its admins make. Studio no longer seeds the earlier roles.
--
-- Grants of the earlier roles are removed, with no reconciliation, except the grants Studio
-- itself made at the organization (bootstrap, owner, invitation, tenant_identity). Nothing
-- gives those again at sign-in, so without them a founder would lose admin access. Each
-- moves to a tier: a holder of Organization administrator or Content steward becomes an
-- Admin, any other holder a Contributor. These grants have no lineage row, so the moved grant
-- is valid as it was. Participant and explicit grants of the earlier roles are dropped; an
-- admin gives them again by hand. Owner (`Owner: %`) and cutover roles stay as they are.

-- The tier roles, as Studio seeds them (authz::tiers), for organizations that do not yet
-- have them. The action lists follow authz::ACTIONS.
INSERT INTO authz_roles(id,org_id,name,actions,builtin,tier)
SELECT gen_random_uuid(),o.id,t.name,t.actions,true,t.tier
FROM organizations o
CROSS JOIN (VALUES
  ('Read only',1::smallint,ARRAY['read','comment','git_read']),
  ('Contributor',2::smallint,ARRAY['read','create','comment','edit','review','approve','execute','release','git_read','git_write','git_merge']),
  ('Admin',3::smallint,ARRAY['read','create','comment','edit','review','approve','execute','release','git_read','git_write','git_merge','manage_access','manage_org','delegate'])
) AS t(name,tier,actions)
WHERE NOT EXISTS(SELECT 1 FROM authz_roles r WHERE r.org_id=o.id AND (r.tier=t.tier OR r.name=t.name))
ON CONFLICT DO NOTHING;

-- Studio's own organization grants move to a tier. The unique key collapses a founder's two
-- bootstrap grants into one Admin grant.
INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,delegable,expires_at,source)
SELECT gen_random_uuid(),g.org_id,g.resource_id,g.subject_type,g.subject_id,tier.id,'allow',bool_or(g.delegable),NULL,g.source
FROM authz_grants g
JOIN authz_roles old ON old.org_id=g.org_id AND old.id=g.role_id AND old.builtin AND old.tier IS NULL AND old.name IN ('Organization administrator','Content steward','Viewer','Commenter','Editor','Reviewer','Executor','Release manager')
JOIN authz_roles tier ON tier.org_id=g.org_id
 AND tier.tier=CASE WHEN old.name IN ('Organization administrator','Content steward') THEN 3 ELSE 2 END
WHERE g.resource_id=g.org_id AND g.effect='allow'
 AND g.source IN ('bootstrap','owner','invitation','tenant_identity')
 AND (g.expires_at IS NULL OR g.expires_at>now())
GROUP BY g.org_id,g.resource_id,g.subject_type,g.subject_id,tier.id,g.source
ON CONFLICT DO NOTHING;

-- A Contributor grant the move made beside an Admin grant from the same source adds nothing.
DELETE FROM authz_grants c
USING authz_roles cr
WHERE cr.org_id=c.org_id AND cr.id=c.role_id AND cr.tier=2
 AND c.resource_id=c.org_id AND c.source IN ('bootstrap','owner','invitation','tenant_identity')
 AND EXISTS(SELECT 1 FROM authz_grants a JOIN authz_roles ar ON ar.org_id=a.org_id AND ar.id=a.role_id AND ar.tier=3
   WHERE a.org_id=c.org_id AND a.resource_id=c.resource_id AND a.subject_type=c.subject_type AND a.subject_id=c.subject_id AND a.source=c.source);

-- Studio pods drop cached decisions for the organizations whose grants change below.
WITH changed AS (
  UPDATE organizations o SET auth_revision=auth_revision+1
  WHERE EXISTS(SELECT 1 FROM authz_roles old WHERE old.org_id=o.id AND old.builtin AND old.tier IS NULL AND old.name IN ('Organization administrator','Content steward','Viewer','Commenter','Editor','Reviewer','Executor','Release manager'))
  RETURNING o.id,o.auth_revision
)
INSERT INTO authz_invalidation_outbox(org_id,revision) SELECT id,auth_revision FROM changed;

-- Lineage rows go with their grants (ON DELETE CASCADE).
DELETE FROM authz_grants g USING authz_roles old WHERE old.org_id=g.org_id AND old.id=g.role_id AND old.builtin AND old.tier IS NULL AND old.name IN ('Organization administrator','Content steward','Viewer','Commenter','Editor','Reviewer','Executor','Release manager');
DELETE FROM authz_roles old WHERE old.builtin AND old.tier IS NULL AND old.name IN ('Organization administrator','Content steward','Viewer','Commenter','Editor','Reviewer','Executor','Release manager');
