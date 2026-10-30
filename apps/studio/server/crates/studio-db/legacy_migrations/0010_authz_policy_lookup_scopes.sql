-- Bound policy evaluation to indexed actor grants before running lineage checks.
CREATE OR REPLACE FUNCTION authz_permission_valid(org UUID, actor UUID, resource UUID, action TEXT, delegation BOOLEAN, visited UUID[]) RETURNS BOOLEAN LANGUAGE plpgsql STABLE AS $$
DECLARE kind_value TEXT; guest BOOLEAN; allowed BOOLEAN := FALSE; candidate RECORD;
BEGIN
 IF NOT authz_member_valid(org,actor) OR cardinality(visited)>32 THEN RETURN FALSE; END IF;
 SELECT kind INTO kind_value FROM resources WHERE org_id=org AND id=resource;
 IF kind_value IS NULL OR (action='manage_org' AND kind_value<>'organization') THEN RETURN FALSE; END IF;
 SELECT m.kind='guest' INTO guest FROM memberships m WHERE m.org_id=org AND m.user_id=actor;
 IF guest AND (kind_value IN ('organization','business_unit','project') OR action NOT IN ('read','comment','edit','create','review','approve')) THEN RETURN FALSE; END IF;
 FOR candidate IN
 WITH RECURSIVE actor_grants AS MATERIALIZED (
  SELECT g.* FROM authz_grants g WHERE g.org_id=org AND g.subject_type='user' AND g.subject_id=actor AND g.resource_id IN (SELECT id FROM a UNION SELECT org)
  UNION ALL SELECT g.* FROM authz_group_members gm JOIN authz_grants g ON g.org_id=gm.org_id AND g.subject_type='group' AND g.subject_id=gm.group_id
  WHERE gm.org_id=org AND gm.user_id=actor AND g.resource_id IN (SELECT id FROM a UNION SELECT org) AND EXISTS(SELECT 1 FROM memberships m WHERE m.org_id=org AND m.user_id=actor AND m.kind<>'guest')
 ), a AS (
  SELECT id,parent_id,private,FALSE AS blocked,0 AS depth,ARRAY[id] AS seen FROM resources WHERE org_id=org AND id=resource
  UNION ALL SELECT p.id,p.parent_id,p.private,a.blocked OR a.private,a.depth+1,a.seen||p.id FROM a JOIN resources p ON p.org_id=org AND p.id=a.parent_id WHERE NOT p.id=ANY(a.seen) AND a.depth<128
 ), scopes AS(SELECT id,blocked FROM a UNION SELECT org,TRUE)
 SELECT g.id,g.effect,g.delegable,s.blocked,FALSE AS overflow FROM scopes s JOIN actor_grants g ON g.org_id=org AND g.resource_id=s.id JOIN authz_roles r ON r.org_id=g.org_id AND r.id=g.role_id
 WHERE action=ANY(r.actions) AND (g.expires_at IS NULL OR g.expires_at>now())
 AND ((g.subject_type='user' AND g.subject_id=actor) OR (NOT guest AND g.subject_type='group' AND EXISTS(SELECT 1 FROM authz_group_members gm WHERE gm.org_id=org AND gm.user_id=actor AND gm.group_id=g.subject_id)))
 UNION ALL SELECT NULL::uuid,'deny',FALSE,FALSE,TRUE FROM a WHERE depth=128 AND parent_id IS NOT NULL
 LOOP
  IF candidate.overflow THEN RETURN FALSE; END IF;
  IF authz_grant_valid(candidate.id,action,visited) THEN
   IF candidate.effect='deny' THEN RETURN FALSE; END IF;
   IF NOT candidate.blocked AND (NOT delegation OR candidate.delegable) THEN allowed:=TRUE; END IF;
  END IF;
 END LOOP;
 RETURN allowed;
END $$;

CREATE OR REPLACE FUNCTION authz_permission_expiry(org_uuid UUID, actor_uuid UUID, resource_uuid UUID, action_value TEXT, delegation BOOLEAN, visited UUID[]) RETURNS TIMESTAMPTZ LANGUAGE plpgsql STABLE AS $$
DECLARE candidate RECORD; best TIMESTAMPTZ := now(); candidate_expiry TIMESTAMPTZ;
BEGIN
 IF NOT authz_permission_valid(org_uuid,actor_uuid,resource_uuid,action_value,delegation,visited) THEN RETURN best; END IF;
 FOR candidate IN WITH RECURSIVE actor_grants AS MATERIALIZED (
  SELECT g.* FROM authz_grants g WHERE g.org_id=org_uuid AND g.subject_type='user' AND g.subject_id=actor_uuid AND g.resource_id IN (SELECT id FROM a UNION SELECT org_uuid)
  UNION ALL SELECT g.* FROM authz_group_members gm JOIN authz_grants g ON g.org_id=gm.org_id AND g.subject_type='group' AND g.subject_id=gm.group_id
  WHERE gm.org_id=org_uuid AND gm.user_id=actor_uuid AND g.resource_id IN (SELECT id FROM a UNION SELECT org_uuid) AND EXISTS(SELECT 1 FROM memberships m WHERE m.org_id=org_uuid AND m.user_id=actor_uuid AND m.kind<>'guest')
 ), a AS(
  SELECT id,parent_id,private,FALSE AS blocked,0 AS depth,ARRAY[id] AS seen FROM resources WHERE org_id=org_uuid AND id=resource_uuid
  UNION ALL SELECT p.id,p.parent_id,p.private,a.blocked OR a.private,a.depth+1,a.seen||p.id FROM a JOIN resources p ON p.org_id=org_uuid AND p.id=a.parent_id WHERE NOT p.id=ANY(a.seen) AND a.depth<128
 ) SELECT DISTINCT g.id FROM a JOIN actor_grants g ON g.org_id=org_uuid AND g.resource_id=a.id JOIN authz_roles r ON r.org_id=g.org_id AND r.id=g.role_id
 WHERE NOT a.blocked AND g.effect='allow' AND (NOT delegation OR g.delegable) AND action_value=ANY(r.actions)
 AND ((g.subject_type='user' AND g.subject_id=actor_uuid) OR (g.subject_type='group' AND EXISTS(SELECT 1 FROM authz_group_members gm WHERE gm.org_id=org_uuid AND gm.user_id=actor_uuid AND gm.group_id=g.subject_id)))
 LOOP
  candidate_expiry:=authz_grant_expiry(candidate.id,action_value,visited);
  IF candidate_expiry>best THEN best:=candidate_expiry; END IF;
 END LOOP;
 RETURN best;
END $$;
