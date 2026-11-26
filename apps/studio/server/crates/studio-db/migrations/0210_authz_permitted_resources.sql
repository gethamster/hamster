-- Listings check many resources for one actor and one action. authz_permission_valid, called
-- once per row, re-reads the actor's membership, walks each resource's ancestors and validates
-- every matching grant, lineage included, even after one grant has already proved access. An
-- owner's grants on a thread carry lineage to the project, and the project's to the
-- organization, so each row re-proves the same delegation chain: about 20 ms a row on Foundry,
-- 2026-11-26, and a 703-thread organization's thread list ran past the 30 s callback limit.
--
-- authz_permitted_resources(org,actor,ids,action) returns exactly the ids for which
-- authz_permission_valid(org,actor,id,action,false,ARRAY[]::uuid[]) is true, in one statement:
--   - the member check and the guest rule are evaluated once;
--   - the ancestor chains (the `a` CTE of authz_scope_grants) are walked together, with the same
--     depth, blocked flag, cycle guard and overflow row;
--   - the actor's user and group grants are read once for every scope on those chains;
--   - tier shadowing and the organization-source rule are applied per resource, with depth
--     measured along that resource's own chain;
--   - a grant without lineage that matches the action and has not expired is valid, as
--     authz_grant_valid decides; a grant with lineage is checked with authz_grant_valid once per
--     distinct (grant, action), and an allow with lineage only for resources no cheaper allow
--     already decides. At the top level authz_grant_valid gets an empty visited list, so its
--     answer depends on nothing but the grant and the action.
-- The answer is: no overflow, no valid denial, and a valid allow on an unblocked scope.
-- authz_permission_valid stays the policy for single checks and for delegation.
CREATE FUNCTION authz_permitted_resources(org uuid, actor uuid, resource_ids uuid[], action text)
RETURNS SETOF uuid
LANGUAGE plpgsql STABLE
AS $$
DECLARE guest BOOLEAN; admin_root BOOLEAN := authz_org_admin_implies(action,false);
BEGIN
 IF NOT authz_member_valid(org,actor) THEN RETURN; END IF;
 SELECT COALESCE(bool_or(m.kind='guest'),false) INTO guest FROM memberships m WHERE m.org_id=org AND m.user_id=actor;
 IF guest AND action NOT IN ('read','comment','edit','create','review','approve') THEN RETURN; END IF;
 -- Planned on each call with the actual values: a cached generic plan cannot see how many
 -- resources and grants there are and picks nested loops over them.
 RETURN QUERY EXECUTE '
 WITH RECURSIVE requested AS MATERIALIZED (
  SELECT r.id,r.parent_id,r.private FROM resources r
  WHERE r.org_id=$1 AND r.id=ANY($3)
   AND NOT ($4=''manage_org'' AND r.kind<>''organization'')
   AND NOT ($5 AND r.kind IN (''organization'',''business_unit'',''project''))
 ), a AS (
  SELECT q.id AS root,q.id,q.parent_id,q.private,FALSE AS blocked,0 AS depth,ARRAY[q.id] AS seen FROM requested q
  UNION ALL SELECT a.root,p.id,p.parent_id,p.private,a.blocked OR a.private,a.depth+1,a.seen||p.id
  FROM a CROSS JOIN LATERAL (SELECT r.id,r.parent_id,r.private FROM resources r WHERE r.org_id=$1 AND r.id=a.parent_id OFFSET 0) p
  WHERE NOT p.id=ANY(a.seen) AND a.depth<128
 ), chain AS MATERIALIZED (SELECT root,id,parent_id,blocked,depth FROM a),
 overflowed AS MATERIALIZED (SELECT DISTINCT root FROM chain WHERE depth=128 AND parent_id IS NOT NULL),
 actor_grants AS MATERIALIZED (
  SELECT g.id,g.effect,g.resource_id,g.expires_at,g.subject_type,g.subject_id,g.source,ro.actions,ro.tier
  FROM (SELECT DISTINCT id FROM chain UNION SELECT $1) s
  CROSS JOIN LATERAL (SELECT * FROM authz_grants g WHERE g.org_id=$1 AND g.subject_type=''user'' AND g.subject_id=$2 AND g.resource_id=s.id OFFSET 0) g
  JOIN authz_roles ro ON ro.org_id=g.org_id AND ro.id=g.role_id
  UNION ALL
  SELECT g.id,g.effect,g.resource_id,g.expires_at,g.subject_type,g.subject_id,g.source,ro.actions,ro.tier
  FROM (SELECT DISTINCT id FROM chain UNION SELECT $1) s
  CROSS JOIN LATERAL (SELECT g.* FROM authz_group_members gm JOIN authz_grants g ON g.org_id=gm.org_id AND g.subject_type=''group'' AND g.subject_id=gm.group_id WHERE gm.org_id=$1 AND gm.user_id=$2 AND g.resource_id=s.id OFFSET 0) g
  JOIN authz_roles ro ON ro.org_id=g.org_id AND ro.id=g.role_id
  WHERE EXISTS(SELECT 1 FROM memberships m WHERE m.org_id=$1 AND m.user_id=$2 AND m.kind<>''guest'')
 ), grants AS MATERIALIZED (
  SELECT g.*,
   g.tier IS NOT NULL AND g.effect=''allow'' AS tiered,
   g.source=''role'' AND g.tier IS NOT NULL AND g.effect=''allow'' AND (g.expires_at IS NULL OR g.expires_at>now()) AS live_tier,
   EXISTS(SELECT 1 FROM authz_grant_lineage l WHERE l.grant_id=g.id) AS linked
  FROM actor_grants g
 ),
 -- The weighed rows of authz_scope_grants, for each resource: a grant on the organization weighs 129
 -- and is open only where the organization is on the chain unblocked; one on the chain weighs
 -- its depth there and is open where the chain is.
 placed AS MATERIALIZED (
  SELECT q.id AS root,g.id,129 AS depth,EXISTS(SELECT 1 FROM chain c WHERE c.root=q.id AND c.id=$1 AND NOT c.blocked) AS open
  FROM requested q CROSS JOIN grants g WHERE g.resource_id=$1
  UNION ALL
  SELECT c.root,g.id,c.depth,NOT c.blocked FROM chain c JOIN grants g ON g.resource_id=c.id WHERE c.id<>$1
 ),
 tier_valid AS MATERIALIZED (
  SELECT g.id FROM grants g WHERE g.live_tier AND (NOT g.linked OR authz_grant_valid(g.id,g.actions[1],ARRAY[]::uuid[]))
 ),
 tier_floor AS MATERIALIZED (
  SELECT p.root,g.subject_type,g.subject_id,min(p.depth) AS depth
  FROM placed p JOIN grants g ON g.id=p.id JOIN tier_valid v ON v.id=g.id
  GROUP BY p.root,g.subject_type,g.subject_id
 ),
 org_tier AS MATERIALIZED (
  SELECT DISTINCT g.subject_type,g.subject_id FROM grants g JOIN tier_valid v ON v.id=g.id WHERE g.resource_id=$1
 ),
 candidates AS MATERIALIZED (
  SELECT p.root,g.id,g.effect,g.linked,p.open,CASE WHEN $4=ANY(g.actions) THEN $4 ELSE ''manage_org'' END AS checked_action
  FROM placed p JOIN grants g ON g.id=p.id
  WHERE ($4=ANY(g.actions) OR ($6 AND g.resource_id=$1 AND g.effect=''allow'' AND ''manage_org''=ANY(g.actions)))
   AND (g.expires_at IS NULL OR g.expires_at>now())
   AND NOT (g.tiered AND EXISTS(SELECT 1 FROM tier_floor f WHERE f.root=p.root AND f.subject_type=g.subject_type AND f.subject_id=g.subject_id AND f.depth<p.depth))
   AND NOT (g.resource_id=$1 AND g.effect=''allow'' AND g.source IN (''tenant_identity'',''invitation'',''bootstrap'') AND EXISTS(SELECT 1 FROM org_tier o WHERE o.subject_type=g.subject_type AND o.subject_id=g.subject_id))
 ),
 linked_denials AS MATERIALIZED (
  SELECT d.id,d.checked_action FROM (SELECT DISTINCT id,checked_action FROM candidates WHERE effect=''deny'' AND linked) d
  WHERE authz_grant_valid(d.id,d.checked_action,ARRAY[]::uuid[])
 ),
 refused AS MATERIALIZED (
  SELECT root FROM overflowed
  UNION SELECT c.root FROM candidates c WHERE c.effect=''deny'' AND NOT c.linked
  UNION SELECT c.root FROM candidates c JOIN linked_denials d ON d.id=c.id AND d.checked_action=c.checked_action
 ),
 plainly_allowed AS MATERIALIZED (
  SELECT DISTINCT c.root FROM candidates c WHERE c.effect=''allow'' AND c.open AND NOT c.linked
   AND NOT EXISTS(SELECT 1 FROM refused x WHERE x.root=c.root)
 ),
 undecided AS MATERIALIZED (
  SELECT c.root,c.id,c.checked_action FROM candidates c
  WHERE c.effect=''allow'' AND c.open AND c.linked
   AND NOT EXISTS(SELECT 1 FROM refused x WHERE x.root=c.root)
   AND NOT EXISTS(SELECT 1 FROM plainly_allowed x WHERE x.root=c.root)
 ),
 linked_allows AS MATERIALIZED (
  SELECT d.id,d.checked_action FROM (SELECT DISTINCT id,checked_action FROM undecided) d
  WHERE authz_grant_valid(d.id,d.checked_action,ARRAY[]::uuid[])
 )
 SELECT root FROM plainly_allowed
 UNION SELECT u.root FROM undecided u JOIN linked_allows l ON l.id=u.id AND l.checked_action=u.checked_action'
 USING org,actor,resource_ids,action,guest,admin_root;
END $$;

-- A single check stops at the first valid allow once every denial has been checked. The loop
-- used to validate every matching grant even after one had proved access, and each validation
-- of a grant with lineage is a nested check of its issuer, with grants of its own: one more
-- level of owned ancestors multiplied the work. Overflow and denial rows come first, so the
-- first valid allow that may decide is reached only after all of them; allows without lineage
-- come before allows with it. The answer is unchanged.
CREATE OR REPLACE FUNCTION authz_permission_valid(org uuid, actor uuid, resource uuid, action text, delegation boolean, visited uuid[]) RETURNS boolean
    LANGUAGE plpgsql STABLE
    AS $$
DECLARE kind_value TEXT; guest BOOLEAN; candidate RECORD; admin_root BOOLEAN := authz_org_admin_implies(action,delegation);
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
 ORDER BY c.overflow DESC,c.effect='deny' DESC,EXISTS(SELECT 1 FROM authz_grant_lineage l WHERE l.grant_id=c.id)
 LOOP
  IF candidate.overflow THEN RETURN FALSE; END IF;
  IF candidate.effect='deny' THEN
   IF authz_grant_valid(candidate.id,candidate.checked_action,visited) THEN RETURN FALSE; END IF;
  ELSIF NOT candidate.blocked AND (NOT delegation OR candidate.delegable OR candidate.via_admin)
   AND authz_grant_valid(candidate.id,candidate.checked_action,visited) THEN
   RETURN TRUE;
  END IF;
 END LOOP;
 RETURN FALSE;
END $$;
