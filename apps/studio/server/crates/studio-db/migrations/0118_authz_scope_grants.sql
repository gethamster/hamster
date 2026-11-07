-- One definition of the grants a permission check weighs.
--
-- authz_permission_valid, authz_permission_expiry and the batch evaluation in studio-identity
-- (Authorization::evaluate_all) each carried a copy of the same query: walk the resource's
-- ancestors, then read the grants the actor holds, directly or through a group, on each
-- ancestor and on the organization. authz_scope_grants is that query once. Each caller keeps
-- only its own rule over the rows: a check's allow and deny, an expiry's latest allowing
-- grant. The lookups keep 0115's OFFSET 0 fences, so each grant and parent is still an index
-- lookup per ancestor. The function is SQL and inlines into its callers, whose plans are
-- unchanged. The rules are unchanged: actor_grants admits only the actor's own grants and
-- those of groups the actor belongs to as a non-guest member, which is the subject test each
-- copy repeated.
--
-- A row per grant per scope. blocked: a private resource lies between the scope and the
-- resource, or the scope is the organization reached as the mandatory root. overflow: one row
-- with no grant, present when the ancestor walk stopped at its depth limit.

CREATE FUNCTION authz_scope_grants(org_uuid uuid, actor_uuid uuid, resource_uuid uuid) RETURNS TABLE(id uuid, effect text, delegable boolean, actions text[], resource_id uuid, expires_at timestamp with time zone, blocked boolean, overflow boolean)
    LANGUAGE sql STABLE
    AS $$
 WITH RECURSIVE actor_grants AS MATERIALIZED (
  SELECT g.* FROM (SELECT id FROM a UNION SELECT org_uuid) s CROSS JOIN LATERAL (SELECT * FROM authz_grants g WHERE g.org_id=org_uuid AND g.subject_type='user' AND g.subject_id=actor_uuid AND g.resource_id=s.id OFFSET 0) g
  UNION ALL SELECT g.* FROM (SELECT id FROM a UNION SELECT org_uuid) s CROSS JOIN LATERAL (SELECT g.* FROM authz_group_members gm JOIN authz_grants g ON g.org_id=gm.org_id AND g.subject_type='group' AND g.subject_id=gm.group_id WHERE gm.org_id=org_uuid AND gm.user_id=actor_uuid AND g.resource_id=s.id OFFSET 0) g
  WHERE EXISTS(SELECT 1 FROM memberships m WHERE m.org_id=org_uuid AND m.user_id=actor_uuid AND m.kind<>'guest')
 ), a AS (
  SELECT id,parent_id,private,FALSE AS blocked,0 AS depth,ARRAY[id] AS seen FROM resources WHERE org_id=org_uuid AND id=resource_uuid
  UNION ALL SELECT p.id,p.parent_id,p.private,a.blocked OR a.private,a.depth+1,a.seen||p.id FROM a CROSS JOIN LATERAL (SELECT r.id,r.parent_id,r.private FROM resources r WHERE r.org_id=org_uuid AND r.id=a.parent_id OFFSET 0) p WHERE NOT p.id=ANY(a.seen) AND a.depth<128
 ), scopes AS (SELECT id,blocked FROM a UNION SELECT org_uuid,TRUE)
 SELECT g.id,g.effect,g.delegable,r.actions,g.resource_id,g.expires_at,s.blocked,FALSE
 FROM scopes s JOIN actor_grants g ON g.org_id=org_uuid AND g.resource_id=s.id JOIN authz_roles r ON r.org_id=g.org_id AND r.id=g.role_id
 UNION ALL SELECT NULL::uuid,'deny',FALSE,NULL::text[],NULL::uuid,NULL::timestamptz,FALSE,TRUE FROM a WHERE depth=128 AND parent_id IS NOT NULL
$$;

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
 FROM authz_scope_grants(org,actor,resource) c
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

CREATE OR REPLACE FUNCTION authz_permission_expiry(org_uuid uuid, actor_uuid uuid, resource_uuid uuid, action_value text, delegation boolean, visited uuid[]) RETURNS timestamp with time zone
    LANGUAGE plpgsql STABLE
    AS $$
DECLARE candidate RECORD; best TIMESTAMPTZ := now(); candidate_expiry TIMESTAMPTZ; admin_root BOOLEAN := authz_org_admin_implies(action_value,delegation);
BEGIN
 IF NOT authz_permission_valid(org_uuid,actor_uuid,resource_uuid,action_value,delegation,visited) THEN RETURN best; END IF;
 FOR candidate IN SELECT DISTINCT c.id,CASE WHEN action_value=ANY(c.actions) THEN action_value ELSE 'manage_org' END AS checked_action
 FROM authz_scope_grants(org_uuid,actor_uuid,resource_uuid) c
 WHERE NOT c.blocked AND c.effect='allow'
 AND ((action_value=ANY(c.actions) AND (NOT delegation OR c.delegable)) OR (admin_root AND c.resource_id=org_uuid AND 'manage_org'=ANY(c.actions)))
 LOOP
  candidate_expiry:=authz_grant_expiry(candidate.id,candidate.checked_action,visited);
  IF candidate_expiry>best THEN best:=candidate_expiry; END IF;
 END LOOP;
 RETURN best;
END $$;
