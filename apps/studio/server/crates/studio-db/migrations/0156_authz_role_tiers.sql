-- Three access tiers (expand step): Read only (1), Contributor (2) and Admin (3).
--
-- A tier is a built-in role with authz_roles.tier set. Studio seeds the three tier roles in
-- every organization when it starts (no backfill here) and keeps the earlier built-in roles
-- until a later release removes them. A member's tier on a resource is one grant with
-- source='role'; the partial unique index keeps that to one row per subject and resource.
-- authz_grants.source has no CHECK constraint, so the new source needs no constraint change.
--
-- authz_scope_grants now weighs tier grants by scope:
--   * Nearest scope wins. For one subject (a user, or a group), an allowing tier grant on an
--     ancestor is dropped when the same subject holds a live tier assignment (source='role',
--     allowing, unexpired) on a closer scope. Tier grants on the same scope combine. The organization is always the
--     farthest scope. Deny grants never mask and are never masked.
--   * At the organization, a live tier assignment replaces the same subject's tenant_identity,
--     invitation and bootstrap grants there, so Studio can lower a hosted member.
--   * A tier assignment masks only while its grant lineage is valid (authz_grant_valid): an
--     assignment whose issuer lost the authority to give it no longer lowers anyone. The
--     lineage path is passed down (the four-argument form), so a lineage cycle ends.
--   * Admin implies delegation: an allowing Admin tier grant on the organization or on a
--     project is returned as delegable, so its holder can delegate every action the role holds
--     within that scope. authz_permission_valid, authz_permission_expiry and the batch check in
--     studio-identity read delegable from this function, so all three apply the rule.
-- Other grants (owner, participant, cutover and the earlier roles) stay additive.

-- No row has a tier yet, so the check holds for every existing row. The tier is one of three
-- values, so smallint cannot overflow.
-- squawk-ignore prefer-bigint-over-smallint
ALTER TABLE authz_roles ADD COLUMN tier smallint CONSTRAINT authz_roles_tier_check CHECK (tier IN (1, 2, 3));

-- authz_roles holds a few roles per organization; the scan under the write lock is short.
-- squawk-ignore require-concurrent-index-creation
CREATE UNIQUE INDEX authz_roles_org_tier ON authz_roles(org_id, tier) WHERE tier IS NOT NULL;

-- The predicate matches no existing row; the build is one scan of authz_grants under the
-- migration's lock_timeout, and a timeout rolls the whole migration back cleanly.
-- squawk-ignore require-concurrent-index-creation
CREATE UNIQUE INDEX authz_grants_role_assignment ON authz_grants(org_id, resource_id, subject_type, subject_id) WHERE source = 'role';

-- The grants a check weighs, with the lineage path already being validated (visited), so a
-- tier assignment is checked for validity before it masks anything and a lineage cycle ends.
CREATE FUNCTION authz_scope_grants(org_uuid uuid, actor_uuid uuid, resource_uuid uuid, visited uuid[]) RETURNS TABLE(id uuid, effect text, delegable boolean, actions text[], resource_id uuid, expires_at timestamp with time zone, blocked boolean, overflow boolean)
    LANGUAGE sql STABLE
    AS $$
 WITH RECURSIVE actor_grants AS MATERIALIZED (
  SELECT g.* FROM (SELECT id FROM a UNION SELECT org_uuid) s CROSS JOIN LATERAL (SELECT * FROM authz_grants g WHERE g.org_id=org_uuid AND g.subject_type='user' AND g.subject_id=actor_uuid AND g.resource_id=s.id OFFSET 0) g
  UNION ALL SELECT g.* FROM (SELECT id FROM a UNION SELECT org_uuid) s CROSS JOIN LATERAL (SELECT g.* FROM authz_group_members gm JOIN authz_grants g ON g.org_id=gm.org_id AND g.subject_type='group' AND g.subject_id=gm.group_id WHERE gm.org_id=org_uuid AND gm.user_id=actor_uuid AND g.resource_id=s.id OFFSET 0) g
  WHERE EXISTS(SELECT 1 FROM memberships m WHERE m.org_id=org_uuid AND m.user_id=actor_uuid AND m.kind<>'guest')
 ), a AS (
  SELECT id,parent_id,private,kind,FALSE AS blocked,0 AS depth,ARRAY[id] AS seen FROM resources WHERE org_id=org_uuid AND id=resource_uuid
  UNION ALL SELECT p.id,p.parent_id,p.private,p.kind,a.blocked OR a.private,a.depth+1,a.seen||p.id FROM a CROSS JOIN LATERAL (SELECT r.id,r.parent_id,r.private,r.kind FROM resources r WHERE r.org_id=org_uuid AND r.id=a.parent_id OFFSET 0) p WHERE NOT p.id=ANY(a.seen) AND a.depth<128
 ), scopes AS (SELECT id,blocked FROM a UNION SELECT org_uuid,TRUE),
 weighed AS MATERIALIZED (
  SELECT g.id,g.effect,g.delegable,r.actions,g.resource_id,g.expires_at,g.subject_type,g.subject_id,g.source,
   r.tier IS NOT NULL AND g.effect='allow' AS tiered,
   g.source='role' AND r.tier IS NOT NULL AND g.effect='allow' AND (g.expires_at IS NULL OR g.expires_at>now()) AS live_tier,
   r.tier=3 AND g.effect='allow' AND (g.resource_id=org_uuid OR EXISTS(SELECT 1 FROM a WHERE a.id=g.resource_id AND a.kind='project')) AS admin,
   CASE WHEN g.resource_id=org_uuid THEN 129 ELSE (SELECT min(a.depth) FROM a WHERE a.id=g.resource_id) END AS depth
  FROM actor_grants g JOIN authz_roles r ON r.org_id=g.org_id AND r.id=g.role_id
 )
 SELECT w.id,w.effect,w.delegable OR COALESCE(w.admin,FALSE),w.actions,w.resource_id,w.expires_at,s.blocked,FALSE
 FROM scopes s JOIN weighed w ON w.resource_id=s.id
 WHERE NOT (w.tiered AND EXISTS(SELECT 1 FROM weighed c WHERE c.live_tier AND c.subject_type=w.subject_type AND c.subject_id=w.subject_id AND c.depth<w.depth AND authz_grant_valid(c.id,c.actions[1],visited)))
 AND NOT (w.resource_id=org_uuid AND w.effect='allow' AND w.source IN ('tenant_identity','invitation','bootstrap') AND EXISTS(SELECT 1 FROM weighed c WHERE c.live_tier AND c.resource_id=org_uuid AND c.subject_type=w.subject_type AND c.subject_id=w.subject_id AND authz_grant_valid(c.id,c.actions[1],visited)))
 UNION ALL SELECT NULL::uuid,'deny',FALSE,NULL::text[],NULL::uuid,NULL::timestamptz,FALSE,TRUE FROM a WHERE depth=128 AND parent_id IS NOT NULL
$$;

-- Earlier callers, including Studio pods of the previous release, keep the three-argument form.
CREATE OR REPLACE FUNCTION authz_scope_grants(org_uuid uuid, actor_uuid uuid, resource_uuid uuid) RETURNS TABLE(id uuid, effect text, delegable boolean, actions text[], resource_id uuid, expires_at timestamp with time zone, blocked boolean, overflow boolean)
    LANGUAGE sql STABLE
    AS $$
 SELECT * FROM authz_scope_grants(org_uuid,actor_uuid,resource_uuid,ARRAY[]::uuid[])
$$;

-- Unchanged except that each passes its lineage path to authz_scope_grants.
CREATE OR REPLACE FUNCTION authz_permission_expiry(org_uuid uuid, actor_uuid uuid, resource_uuid uuid, action_value text, delegation boolean, visited uuid[]) RETURNS timestamp with time zone
    LANGUAGE plpgsql STABLE
    AS $$
DECLARE candidate RECORD; best TIMESTAMPTZ := now(); candidate_expiry TIMESTAMPTZ; admin_root BOOLEAN := authz_org_admin_implies(action_value,delegation);
BEGIN
 IF NOT authz_permission_valid(org_uuid,actor_uuid,resource_uuid,action_value,delegation,visited) THEN RETURN best; END IF;
 FOR candidate IN SELECT DISTINCT c.id,CASE WHEN action_value=ANY(c.actions) THEN action_value ELSE 'manage_org' END AS checked_action
 FROM authz_scope_grants(org_uuid,actor_uuid,resource_uuid,visited) c
 WHERE NOT c.blocked AND c.effect='allow'
 AND ((action_value=ANY(c.actions) AND (NOT delegation OR c.delegable)) OR (admin_root AND c.resource_id=org_uuid AND 'manage_org'=ANY(c.actions)))
 LOOP
  candidate_expiry:=authz_grant_expiry(candidate.id,candidate.checked_action,visited);
  IF candidate_expiry>best THEN best:=candidate_expiry; END IF;
 END LOOP;
 RETURN best;
END $$;

CREATE OR REPLACE FUNCTION authz_permission_valid(org uuid, actor uuid, resource uuid, action text, delegation boolean, visited uuid[]) RETURNS boolean
    LANGUAGE plpgsql STABLE
    AS $$
DECLARE kind_value TEXT; guest BOOLEAN; allowed BOOLEAN := FALSE; candidate RECORD; admin_root BOOLEAN := authz_org_admin_implies(action,delegation);
BEGIN
 IF NOT authz_member_valid(org,actor) OR cardinality(visited)>32 THEN RETURN FALSE; END IF;
 SELECT kind INTO kind_value FROM resources WHERE org_id=org AND id=resource;
 IF kind_value IS NULL OR (action='manage_org' AND kind_value<>'organization') THEN RETURN FALSE; END IF;
 SELECT m.kind='guest' INTO guest FROM memberships m WHERE m.org_id=org AND m.user_id=actor;
 IF guest AND (kind_value IN ('organization','business_unit','project') OR action NOT IN ('read','comment','edit','create','review','approve')) THEN RETURN FALSE; END IF;
 FOR candidate IN
 SELECT c.id,c.effect,c.delegable,c.blocked,c.overflow,
  CASE WHEN action=ANY(c.actions) THEN action ELSE 'manage_org' END AS checked_action,
  NOT action=ANY(c.actions) AS via_admin
 FROM authz_scope_grants(org,actor,resource,visited) c
 WHERE c.overflow OR ((action=ANY(c.actions) OR (admin_root AND c.resource_id=org AND c.effect='allow' AND 'manage_org'=ANY(c.actions))) AND (c.expires_at IS NULL OR c.expires_at>now()))
 LOOP
  IF candidate.overflow THEN RETURN FALSE; END IF;
  IF authz_grant_valid(candidate.id,candidate.checked_action,visited) THEN
   IF candidate.effect='deny' THEN RETURN FALSE; END IF;
   IF NOT candidate.blocked AND (NOT delegation OR candidate.delegable OR candidate.via_admin) THEN allowed:=TRUE; END IF;
  END IF;
 END LOOP;
 RETURN allowed;
END $$;
