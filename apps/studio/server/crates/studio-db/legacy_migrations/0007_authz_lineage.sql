-- Delegated authority is evaluated live, including revocation of issuer membership,
-- groups, inherited source permissions, and expiry. Cycles cannot sustain access.
CREATE TABLE authz_grant_lineage (
 grant_id UUID PRIMARY KEY REFERENCES authz_grants(id) ON DELETE CASCADE,
 org_id UUID NOT NULL REFERENCES organizations(id),
 issuer_id UUID NOT NULL REFERENCES users(id),
 authority_resource_id UUID NOT NULL,
 required_actions TEXT[] NOT NULL,
 require_delegable BOOLEAN NOT NULL DEFAULT TRUE,
 require_manage_access BOOLEAN NOT NULL DEFAULT TRUE,
 FOREIGN KEY(org_id,authority_resource_id) REFERENCES resources(org_id,id)
);
CREATE INDEX authz_lineage_issuer ON authz_grant_lineage(org_id,issuer_id,authority_resource_id);

CREATE FUNCTION authz_member_valid(org UUID, actor UUID) RETURNS BOOLEAN LANGUAGE SQL STABLE AS $$
 SELECT EXISTS(
 SELECT 1 FROM memberships m JOIN users u ON u.id=m.user_id
 WHERE m.org_id=org AND m.user_id=actor AND m.active AND u.active
 AND (u.google_subject IS NULL OR u.google_subject LIKE 'smoke:%'
 OR EXISTS(SELECT 1 FROM browser_bootstraps b WHERE b.user_id=u.id)
 OR EXISTS(SELECT 1 FROM browser_invitations i WHERE i.google_subject=u.google_subject AND i.org_id=org AND i.revoked_at IS NULL AND (i.expires_at IS NULL OR i.expires_at>now())))
 )
$$;

-- Forward declarations support mutually recursive policy/lineage evaluation.
CREATE FUNCTION authz_grant_valid(p_grant UUID, action TEXT, visited UUID[]) RETURNS BOOLEAN LANGUAGE plpgsql STABLE AS $$ BEGIN RETURN FALSE; END $$;
CREATE FUNCTION authz_permission_valid(org UUID, actor UUID, resource UUID, action TEXT, delegation BOOLEAN, visited UUID[]) RETURNS BOOLEAN LANGUAGE plpgsql STABLE AS $$
DECLARE kind_value TEXT; guest BOOLEAN; allowed BOOLEAN := FALSE; candidate RECORD;
BEGIN
 IF NOT authz_member_valid(org,actor) OR cardinality(visited)>32 THEN RETURN FALSE; END IF;
 SELECT kind INTO kind_value FROM resources WHERE org_id=org AND id=resource;
 IF kind_value IS NULL OR (action='manage_org' AND kind_value<>'organization') THEN RETURN FALSE; END IF;
 SELECT m.kind='guest' INTO guest FROM memberships m WHERE m.org_id=org AND m.user_id=actor;
 IF guest AND (kind_value IN ('organization','business_unit','project') OR action NOT IN ('read','comment','edit','create','review','approve')) THEN RETURN FALSE; END IF;
 FOR candidate IN
 WITH RECURSIVE a AS (
  SELECT id,parent_id,private,FALSE AS blocked,0 AS depth,ARRAY[id] AS seen FROM resources WHERE org_id=org AND id=resource
  UNION ALL SELECT p.id,p.parent_id,p.private,a.blocked OR a.private,a.depth+1,a.seen||p.id FROM a JOIN resources p ON p.org_id=org AND p.id=a.parent_id WHERE NOT p.id=ANY(a.seen) AND a.depth<128
 ), scopes AS(SELECT id,blocked FROM a UNION SELECT org,TRUE)
 SELECT g.id,g.effect,g.delegable,s.blocked,FALSE AS overflow FROM scopes s JOIN authz_grants g ON g.org_id=org AND g.resource_id=s.id JOIN authz_roles r ON r.org_id=g.org_id AND r.id=g.role_id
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
CREATE OR REPLACE FUNCTION authz_grant_valid(p_grant UUID, action TEXT, visited UUID[]) RETURNS BOOLEAN LANGUAGE plpgsql STABLE AS $$
DECLARE lineage RECORD; required TEXT; grant_row RECORD;
BEGIN
 IF p_grant=ANY(visited) OR cardinality(visited)>32 THEN RETURN FALSE; END IF;
 SELECT g.*,r.actions INTO grant_row FROM authz_grants g JOIN authz_roles r ON r.org_id=g.org_id AND r.id=g.role_id WHERE g.id=p_grant;
 IF NOT FOUND OR NOT action=ANY(grant_row.actions) OR (grant_row.expires_at IS NOT NULL AND grant_row.expires_at<=now()) THEN RETURN FALSE; END IF;
 SELECT * INTO lineage FROM authz_grant_lineage WHERE grant_id=p_grant;
 IF NOT FOUND THEN RETURN TRUE; END IF;
 IF NOT authz_member_valid(lineage.org_id,lineage.issuer_id) THEN RETURN FALSE; END IF;
 IF lineage.require_manage_access AND NOT authz_permission_valid(lineage.org_id,lineage.issuer_id,lineage.authority_resource_id,'manage_access',FALSE,visited||p_grant) THEN RETURN FALSE; END IF;
 FOREACH required IN ARRAY lineage.required_actions LOOP
  IF NOT authz_permission_valid(lineage.org_id,lineage.issuer_id,lineage.authority_resource_id,required,lineage.require_delegable,visited||p_grant) THEN RETURN FALSE; END IF;
 END LOOP;
 RETURN TRUE;
END $$;

-- Reserve bounded system roles; never create a role per artifact.
UPDATE authz_roles SET name='Custom '||name WHERE name LIKE 'Owner: %' AND NOT builtin;
INSERT INTO authz_roles(id,org_id,name,actions,builtin)
 SELECT md5(o.id::text||':owner-role:'||a)::uuid,o.id,'Owner: '||a,ARRAY[a],true
 FROM organizations o CROSS JOIN unnest(ARRAY['read','create','comment','edit','review','approve','execute','release','manage_access','delegate']::text[]) a
 ON CONFLICT(org_id,name) DO NOTHING;
-- Remove pre-cap owner policies before recreating rights against their parent.
CREATE TEMP TABLE legacy_foundry_owners ON COMMIT DROP AS
 SELECT DISTINCT g.org_id,g.resource_id,g.subject_id AS user_id,COALESCE(r.parent_id,r.org_id) AS parent_id
 FROM authz_grants g JOIN authz_roles role ON role.id=g.role_id AND role.org_id=g.org_id JOIN resources r ON r.id=g.resource_id AND r.org_id=g.org_id
 WHERE g.source='owner' AND r.kind<>'organization' AND (role.name='Content steward' OR role.name LIKE 'Owner: %');
DELETE FROM authz_grants g USING legacy_foundry_owners old WHERE g.org_id=old.org_id AND g.resource_id=old.resource_id AND g.subject_id=old.user_id AND g.source='owner';
INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source)
 SELECT md5(o.resource_id::text||o.user_id::text||r.name||':authored')::uuid,o.org_id,o.resource_id,'user',o.user_id,r.id,'allow','owner_authored'
 FROM legacy_foundry_owners o JOIN authz_roles r ON r.org_id=o.org_id AND r.name IN ('Owner: read','Owner: create','Owner: comment','Owner: edit')
 ON CONFLICT DO NOTHING;
DO $$
DECLARE owner RECORD; role RECORD; new_grant UUID; delegated BOOLEAN; action_value TEXT;
BEGIN
 FOR owner IN WITH RECURSIVE path AS(
  SELECT old.*,r.parent_id AS next,0 AS depth,ARRAY[r.id] AS seen FROM legacy_foundry_owners old JOIN resources r ON r.id=old.resource_id
  UNION ALL SELECT p.org_id,p.resource_id,p.user_id,p.parent_id,r.parent_id,p.depth+1,p.seen||r.id FROM path p JOIN resources r ON r.id=p.next AND r.org_id=p.org_id WHERE NOT r.id=ANY(p.seen) AND p.depth<128
 ) SELECT org_id,resource_id,user_id,parent_id,max(depth) AS depth FROM path GROUP BY org_id,resource_id,user_id,parent_id ORDER BY max(depth)
 LOOP
  FOR role IN SELECT * FROM authz_roles WHERE org_id=owner.org_id AND name LIKE 'Owner: %' LOOP
   action_value:=role.actions[1];
   FOR delegated IN SELECT FALSE UNION ALL SELECT TRUE LOOP
    IF (NOT delegated AND action_value NOT IN ('read','comment','edit','create') AND authz_permission_valid(owner.org_id,owner.user_id,owner.parent_id,action_value,FALSE,ARRAY[]::uuid[])) OR
       (delegated AND authz_permission_valid(owner.org_id,owner.user_id,owner.parent_id,action_value,TRUE,ARRAY[]::uuid[]) AND authz_permission_valid(owner.org_id,owner.user_id,owner.parent_id,'delegate',TRUE,ARRAY[]::uuid[])) THEN
      new_grant:=md5(owner.resource_id::text||owner.user_id::text||role.id::text||delegated::text)::uuid;
      INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source,delegable) VALUES(new_grant,owner.org_id,owner.resource_id,'user',owner.user_id,role.id,'allow',CASE WHEN delegated THEN 'owner_delegate' ELSE 'owner_cap' END,delegated) ON CONFLICT DO NOTHING;
      INSERT INTO authz_grant_lineage(grant_id,org_id,issuer_id,authority_resource_id,required_actions,require_delegable,require_manage_access) VALUES(new_grant,owner.org_id,owner.user_id,owner.parent_id,CASE WHEN delegated THEN ARRAY[action_value,'delegate'] ELSE ARRAY[action_value] END,delegated,FALSE) ON CONFLICT DO NOTHING;
    END IF;
   END LOOP;
  END LOOP;
 END LOOP;
END $$;
CREATE INDEX resources_authorized_listing ON resources(org_id,kind,updated_at DESC,id);
-- Record an honest expiry ceiling as well as checking live source authority.
CREATE FUNCTION authz_grant_expiry(grant_uuid UUID, action_value TEXT, visited UUID[]) RETURNS TIMESTAMPTZ LANGUAGE plpgsql STABLE AS $$ BEGIN RETURN now(); END $$;
CREATE FUNCTION authz_permission_expiry(org_uuid UUID, actor_uuid UUID, resource_uuid UUID, action_value TEXT, delegation BOOLEAN, visited UUID[]) RETURNS TIMESTAMPTZ LANGUAGE plpgsql STABLE AS $$
DECLARE candidate RECORD; best TIMESTAMPTZ := now(); candidate_expiry TIMESTAMPTZ;
BEGIN
 IF NOT authz_permission_valid(org_uuid,actor_uuid,resource_uuid,action_value,delegation,visited) THEN RETURN best; END IF;
 FOR candidate IN WITH RECURSIVE a AS(
  SELECT id,parent_id,private,FALSE AS blocked,0 AS depth,ARRAY[id] AS seen FROM resources WHERE org_id=org_uuid AND id=resource_uuid
  UNION ALL SELECT p.id,p.parent_id,p.private,a.blocked OR a.private,a.depth+1,a.seen||p.id FROM a JOIN resources p ON p.org_id=org_uuid AND p.id=a.parent_id WHERE NOT p.id=ANY(a.seen) AND a.depth<128
 ) SELECT DISTINCT g.id FROM a JOIN authz_grants g ON g.org_id=org_uuid AND g.resource_id=a.id JOIN authz_roles r ON r.org_id=g.org_id AND r.id=g.role_id
 WHERE NOT a.blocked AND g.effect='allow' AND (NOT delegation OR g.delegable) AND action_value=ANY(r.actions)
 AND ((g.subject_type='user' AND g.subject_id=actor_uuid) OR (g.subject_type='group' AND EXISTS(SELECT 1 FROM authz_group_members gm WHERE gm.org_id=org_uuid AND gm.user_id=actor_uuid AND gm.group_id=g.subject_id)))
 LOOP
  candidate_expiry:=authz_grant_expiry(candidate.id,action_value,visited);
  IF candidate_expiry>best THEN best:=candidate_expiry; END IF;
 END LOOP;
 RETURN best;
END $$;
CREATE OR REPLACE FUNCTION authz_grant_expiry(grant_uuid UUID, action_value TEXT, visited UUID[]) RETURNS TIMESTAMPTZ LANGUAGE plpgsql STABLE AS $$
DECLARE result TIMESTAMPTZ; lineage RECORD; requirement TEXT; ceiling TIMESTAMPTZ;
BEGIN
 IF NOT authz_grant_valid(grant_uuid,action_value,visited) THEN RETURN now(); END IF;
 SELECT COALESCE(expires_at,'infinity'::timestamptz) INTO result FROM authz_grants WHERE id=grant_uuid;
 SELECT * INTO lineage FROM authz_grant_lineage WHERE grant_id=grant_uuid;
 IF NOT FOUND THEN RETURN result; END IF;
 IF lineage.require_manage_access THEN
  ceiling:=authz_permission_expiry(lineage.org_id,lineage.issuer_id,lineage.authority_resource_id,'manage_access',FALSE,visited||grant_uuid);
  IF ceiling<result THEN result:=ceiling; END IF;
 END IF;
 FOREACH requirement IN ARRAY lineage.required_actions LOOP
  ceiling:=authz_permission_expiry(lineage.org_id,lineage.issuer_id,lineage.authority_resource_id,requirement,lineage.require_delegable,visited||grant_uuid);
  IF ceiling<result THEN result:=ceiling; END IF;
 END LOOP;
 RETURN result;
END $$;
