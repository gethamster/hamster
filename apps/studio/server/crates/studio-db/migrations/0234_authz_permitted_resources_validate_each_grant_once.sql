-- authz_permitted_resources (0210) validates each distinct linked grant once: `linked_denials`
-- and `linked_allows` deduplicate their candidate rows, then call authz_grant_valid. The planner
-- pushed that STABLE call below the DISTINCT, so it ran once per resource row, not once per grant.
-- A member whose admin role another admin granted holds linked grants on the project and the
-- organization, and each validation re-proves the issuer's authority for every action of the
-- role. On Foundry (2026-11-30) checking 194 records for such a member took about 480 ms
-- against 4 ms for a member granted by invitation; 500 threads took 1.1 s. The deduplicated
-- grants are now materialized before validation: 17 ms and 52 ms, with the same results.
--
-- Unchanged otherwise: the same signature, arguments, rules and result.

CREATE OR REPLACE FUNCTION authz_permitted_resources(org uuid, actor uuid, resource_ids uuid[], action text)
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
 linked_deny_grants AS MATERIALIZED (
  SELECT DISTINCT id,checked_action FROM candidates WHERE effect=''deny'' AND linked
 ),
 linked_denials AS MATERIALIZED (
  SELECT d.id,d.checked_action FROM linked_deny_grants d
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
 undecided_grants AS MATERIALIZED (
  SELECT DISTINCT id,checked_action FROM undecided
 ),
 linked_allows AS MATERIALIZED (
  SELECT d.id,d.checked_action FROM undecided_grants d
  WHERE authz_grant_valid(d.id,d.checked_action,ARRAY[]::uuid[])
 )
 SELECT root FROM plainly_allowed
 UNION SELECT u.root FROM undecided u JOIN linked_allows l ON l.id=u.id AND l.checked_action=u.checked_action'
 USING org,actor,resource_ids,action,guest,admin_root;
END $$;
