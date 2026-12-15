--
-- PostgreSQL database dump
--

SET statement_timeout = 0;
SET lock_timeout = 0;
SET idle_in_transaction_session_timeout = 0;
SET transaction_timeout = 0;
SET client_encoding = 'UTF8';
SET standard_conforming_strings = on;
SELECT pg_catalog.set_config('search_path', '', false);
SET check_function_bodies = false;
SET xmloption = content;
SET client_min_messages = warning;
SET row_security = off;

--
-- Name: agent_connection_covers(uuid, uuid); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.agent_connection_covers(connection uuid, project uuid) RETURNS boolean
    LANGUAGE sql STABLE
    AS $$
    SELECT EXISTS(
        SELECT 1 FROM agent_connections c
        WHERE c.id = connection
          AND (c.project_id = project
               OR EXISTS(SELECT 1 FROM agent_connection_projects p
                         WHERE p.connection_id = c.id AND p.project_id = project AND p.org_id = c.org_id))
    )
$$;

--
-- Name: authz_grant_expiry(uuid, text, uuid[]); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.authz_grant_expiry(grant_uuid uuid, action_value text, visited uuid[]) RETURNS timestamp with time zone
    LANGUAGE plpgsql STABLE
    AS $$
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

--
-- Name: authz_grant_valid(uuid, text, uuid[]); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.authz_grant_valid(p_grant uuid, action text, visited uuid[]) RETURNS boolean
    LANGUAGE plpgsql STABLE
    AS $$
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

--
-- Name: authz_member_valid(uuid, uuid); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.authz_member_valid(org uuid, actor uuid) RETURNS boolean
    LANGUAGE sql STABLE
    AS $$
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

--
-- Name: authz_org_admin_implies(text, boolean); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.authz_org_admin_implies(action text, delegation boolean) RETURNS boolean
    LANGUAGE sql IMMUTABLE
    AS $$
 SELECT action IN ('manage_access','delegate') OR (delegation AND action<>'manage_org')
$$;

--
-- Name: authz_permission_expiry(uuid, uuid, uuid, text, boolean, uuid[]); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.authz_permission_expiry(org_uuid uuid, actor_uuid uuid, resource_uuid uuid, action_value text, delegation boolean, visited uuid[]) RETURNS timestamp with time zone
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

--
-- Name: authz_permission_valid(uuid, uuid, uuid, text, boolean, uuid[]); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.authz_permission_valid(org uuid, actor uuid, resource uuid, action text, delegation boolean, visited uuid[]) RETURNS boolean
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

--
-- Name: authz_permitted_resources(uuid, uuid, uuid[], text); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.authz_permitted_resources(org uuid, actor uuid, resource_ids uuid[], action text) RETURNS SETOF uuid
    LANGUAGE plpgsql STABLE
    AS $_$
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
END $_$;

--
-- Name: authz_scope_grants(uuid, uuid, uuid); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.authz_scope_grants(org_uuid uuid, actor_uuid uuid, resource_uuid uuid) RETURNS TABLE(id uuid, effect text, delegable boolean, actions text[], resource_id uuid, expires_at timestamp with time zone, blocked boolean, overflow boolean)
    LANGUAGE sql STABLE
    AS $$
 SELECT * FROM authz_scope_grants(org_uuid,actor_uuid,resource_uuid,ARRAY[]::uuid[])
$$;

--
-- Name: authz_scope_grants(uuid, uuid, uuid, uuid[]); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.authz_scope_grants(org_uuid uuid, actor_uuid uuid, resource_uuid uuid, visited uuid[]) RETURNS TABLE(id uuid, effect text, delegable boolean, actions text[], resource_id uuid, expires_at timestamp with time zone, blocked boolean, overflow boolean)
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

--
-- Name: email_binding_epoch(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.email_binding_epoch() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    NEW.email_confirmation_epoch := OLD.email_confirmation_epoch;
    IF (NEW.org_id,NEW.connection_id,NEW.provider,NEW.provider_workspace,NEW.external_member_id,
        NEW.actor_id,NEW.resource_id,NEW.revoked_at) IS DISTINCT FROM
       (OLD.org_id,OLD.connection_id,OLD.provider,OLD.provider_workspace,OLD.external_member_id,
        OLD.actor_id,OLD.resource_id,OLD.revoked_at)
       AND (OLD.provider='email' OR NEW.provider='email')
    THEN NEW.email_confirmation_epoch := OLD.email_confirmation_epoch + 1; END IF;
    RETURN NEW;
END;
$$;

--
-- Name: email_confirmation_immutable(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.email_confirmation_immutable() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF (NEW.id,NEW.org_id,NEW.connection_id,NEW.binding_id,NEW.actor_id,NEW.resource_id,
        NEW.binding_epoch,NEW.uid_validity,NEW.uid,NEW.envelope,NEW.digest,NEW.created_at,NEW.expires_at)
       IS DISTINCT FROM
       (OLD.id,OLD.org_id,OLD.connection_id,OLD.binding_id,OLD.actor_id,OLD.resource_id,
        OLD.binding_epoch,OLD.uid_validity,OLD.uid,OLD.envelope,OLD.digest,OLD.created_at,OLD.expires_at)
       OR (OLD.state <> 'pending' AND NEW.state <> OLD.state)
       OR (OLD.event_id IS NOT NULL AND NEW.event_id IS DISTINCT FROM OLD.event_id)
       OR (OLD.confirmed_at IS NOT NULL AND NEW.confirmed_at IS DISTINCT FROM OLD.confirmed_at)
    THEN RAISE EXCEPTION 'email confirmation envelope and decision are immutable'; END IF;
    RETURN NEW;
END;
$$;

--
-- Name: external_decision_challenge_immutable(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.external_decision_challenge_immutable() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
 IF TG_OP='INSERT' THEN
  IF NEW.state <> 'pending' OR NEW.response_operation_id IS NOT NULL OR NEW.human_decision IS NOT NULL
   OR NEW.responded_by IS NOT NULL OR NEW.responded_at IS NOT NULL
   OR NEW.owning_operation_id IS NOT NULL OR NEW.owning_receipt IS NOT NULL THEN
   RAISE EXCEPTION 'External decisions must start pending without evidence';
  END IF;
  -- A single insertion-time anchor survives delayed transactions and ignores caller clocks.
  NEW.created_at := clock_timestamp();
  NEW.expires_at := NEW.created_at + NEW.expires_in_seconds * interval '1 second';
  RETURN NEW;
 END IF;
 IF OLD.response_operation_id IS NULL AND NEW.response_operation_id IS NOT NULL AND NOT
  (OLD.state='pending' AND NEW.state IN ('approved','declined')) THEN
  RAISE EXCEPTION 'Human evidence requires a response transition';
 END IF;
 IF OLD.owning_operation_id IS NULL AND NEW.owning_operation_id IS NOT NULL AND NOT
  (OLD.state='approved' AND NEW.state='admitted') THEN
  RAISE EXCEPTION 'Owning operation requires admission';
 END IF;
 IF OLD.owning_receipt IS NULL AND NEW.owning_receipt IS NOT NULL AND NOT
  (OLD.state='admitted' AND NEW.state='completed') THEN
  RAISE EXCEPTION 'Owning receipt requires completion';
 END IF;
 IF (to_jsonb(NEW) - ARRAY['state','response_operation_id','human_decision','responded_by','responded_at','owning_operation_id','owning_receipt'])
 IS DISTINCT FROM (to_jsonb(OLD) - ARRAY['state','response_operation_id','human_decision','responded_by','responded_at','owning_operation_id','owning_receipt']) THEN
  RAISE EXCEPTION 'External decision request and admission witness are immutable';
 END IF;
 IF OLD.response_operation_id IS NOT NULL AND
 (NEW.response_operation_id,NEW.human_decision,NEW.responded_by,NEW.responded_at)
 IS DISTINCT FROM (OLD.response_operation_id,OLD.human_decision,OLD.responded_by,OLD.responded_at) THEN
  RAISE EXCEPTION 'External decision human response is immutable';
 END IF;
 IF OLD.owning_operation_id IS NOT NULL AND NEW.owning_operation_id IS DISTINCT FROM OLD.owning_operation_id THEN
  RAISE EXCEPTION 'External decision owning operation is immutable';
 END IF;
 IF OLD.owning_receipt IS NOT NULL AND NEW.owning_receipt IS DISTINCT FROM OLD.owning_receipt THEN
  RAISE EXCEPTION 'External decision owning receipt is immutable';
 END IF;
 IF NEW.state IS DISTINCT FROM OLD.state AND NOT (
 (OLD.state='pending' AND NEW.state IN ('approved','declined','expired','rejected')) OR
 (OLD.state='approved' AND NEW.state IN ('admitted','expired','rejected')) OR
 (OLD.state='admitted' AND NEW.state IN ('completed','rejected'))) THEN
  RAISE EXCEPTION 'Invalid external decision state transition';
 END IF;
 RETURN NEW;
END $$;

--
-- Name: intelligence_native_input_immutable(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.intelligence_native_input_immutable() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
 IF (NEW.id,NEW.org_id,NEW.conversation_id,NEW.session_id,NEW.input_request_id,NEW.input_event_id,NEW.delivery_ids,
     NEW.respondent_id,NEW.target_id,NEW.target_version,NEW.audience,
     NEW.policy_revision,NEW.native_request,NEW.source_snapshot,NEW.created_at)
 IS DISTINCT FROM
    (OLD.id,OLD.org_id,OLD.conversation_id,OLD.session_id,OLD.input_request_id,OLD.input_event_id,OLD.delivery_ids,
     OLD.respondent_id,OLD.target_id,OLD.target_version,OLD.audience,
     OLD.policy_revision,OLD.native_request,OLD.source_snapshot,OLD.created_at) THEN
  RAISE EXCEPTION 'Native input authority and request are immutable';
 END IF;
 IF OLD.reply_operation_id IS NOT NULL AND
    (NEW.reply_operation_id,NEW.reply_value,NEW.replied_by)
    IS DISTINCT FROM (OLD.reply_operation_id,OLD.reply_value,OLD.replied_by) THEN
  RAISE EXCEPTION 'Native input reply identity is immutable';
 END IF;
 RETURN NEW;
END $$;

--
-- Name: intelligence_organization_outbound_immutable(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.intelligence_organization_outbound_immutable() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
 IF (to_jsonb(NEW)-ARRAY['state','authorized_by','responded_at','revoked_at']) IS DISTINCT FROM
    (to_jsonb(OLD)-ARRAY['state','authorized_by','responded_at','revoked_at']) THEN
  RAISE EXCEPTION 'Organization connection scope is immutable';
 END IF;
 IF OLD.authorized_by IS NOT NULL AND (NEW.authorized_by,NEW.responded_at) IS DISTINCT FROM (OLD.authorized_by,OLD.responded_at) THEN
  RAISE EXCEPTION 'Organization connection response is immutable';
 END IF;
 IF OLD.revoked_at IS NOT NULL AND NEW.revoked_at IS DISTINCT FROM OLD.revoked_at THEN
  RAISE EXCEPTION 'Organization connection revocation is immutable';
 END IF;
 IF NEW.state IS DISTINCT FROM OLD.state AND NOT
  ((OLD.state='pending' AND NEW.state IN('approved','denied','revoked')) OR (OLD.state IN('approved','denied') AND NEW.state='revoked')) THEN
  RAISE EXCEPTION 'Invalid organization connection transition';
 END IF;
 RETURN NEW;
END $$;

--
-- Name: intelligence_outbound_immutable(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.intelligence_outbound_immutable() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
 IF (to_jsonb(NEW)-ARRAY['state','attempt_id','authorization_url','callback_digest','callback_url','decline_delivered_at','response_operation_id','native_event_id','responded_at','verified_at','last_content_digest','revoked_at']) IS DISTINCT FROM
    (to_jsonb(OLD)-ARRAY['state','attempt_id','authorization_url','callback_digest','callback_url','decline_delivered_at','response_operation_id','native_event_id','responded_at','verified_at','last_content_digest','revoked_at']) THEN
  RAISE EXCEPTION 'Outbound request scope is immutable';
 END IF;
 IF OLD.attempt_id IS NOT NULL AND (NEW.attempt_id,NEW.authorization_url,NEW.callback_digest,NEW.callback_url) IS DISTINCT FROM (OLD.attempt_id,OLD.authorization_url,OLD.callback_digest,OLD.callback_url) THEN
  RAISE EXCEPTION 'Native outbound authorization attempt is immutable';
 END IF;
 IF OLD.response_operation_id IS NOT NULL AND (NEW.response_operation_id,NEW.native_event_id,NEW.responded_at) IS DISTINCT FROM (OLD.response_operation_id,OLD.native_event_id,OLD.responded_at) THEN
  RAISE EXCEPTION 'Human connection response is immutable';
 END IF;
 IF NEW.state IS DISTINCT FROM OLD.state AND NOT ((OLD.state='pending' AND NEW.state IN('approved','denied','revoked')) OR (OLD.state IN('approved','denied') AND NEW.state='revoked')) THEN
  RAISE EXCEPTION 'Invalid outbound connection transition';
 END IF;
 IF OLD.verified_at IS NOT NULL AND NEW.verified_at IS DISTINCT FROM OLD.verified_at THEN
  RAISE EXCEPTION 'First protected read verification is immutable';
 END IF;
 IF NEW.verified_at IS NOT NULL AND OLD.verified_at IS NULL AND NEW.state<>'approved' THEN
  RAISE EXCEPTION 'A protected read requires owning human approval';
 END IF;
 IF OLD.decline_delivered_at IS NOT NULL AND NEW.decline_delivered_at IS DISTINCT FROM OLD.decline_delivered_at THEN
  RAISE EXCEPTION 'Native decline delivery is immutable';
 END IF;
 IF NEW.decline_delivered_at IS NOT NULL AND NEW.state NOT IN('denied','revoked') THEN
  RAISE EXCEPTION 'Native decline requires human denial';
 END IF;
 RETURN NEW;
END $$;

--
-- Name: preserve_hosted_budget(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.preserve_hosted_budget() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
 RAISE EXCEPTION 'Hosted interactive budgets are immutable';
END $$;

--
-- Name: studio_security_parent_guard(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.studio_security_parent_guard() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
DECLARE cyclic BOOLEAN;
BEGIN
 IF NEW.parent_id IS NOT NULL THEN
  IF TG_TABLE_NAME = 'resources' THEN
   WITH RECURSIVE ancestors AS (
    SELECT id,parent_id,ARRAY[id] AS seen FROM resources WHERE org_id=NEW.org_id AND id=NEW.parent_id
    UNION ALL SELECT p.id,p.parent_id,a.seen||p.id FROM resources p JOIN ancestors a ON p.id=a.parent_id AND p.org_id=NEW.org_id WHERE NOT p.id=ANY(a.seen)
   ) SELECT EXISTS(SELECT 1 FROM ancestors WHERE id=NEW.id) INTO cyclic;
  ELSE
   WITH RECURSIVE ancestors AS (
    SELECT id,parent_id,ARRAY[id] AS seen FROM business_units WHERE org_id=NEW.org_id AND id=NEW.parent_id
    UNION ALL SELECT p.id,p.parent_id,a.seen||p.id FROM business_units p JOIN ancestors a ON p.id=a.parent_id AND p.org_id=NEW.org_id WHERE NOT p.id=ANY(a.seen)
   ) SELECT EXISTS(SELECT 1 FROM ancestors WHERE id=NEW.id) INTO cyclic;
  END IF;
  IF cyclic THEN RAISE EXCEPTION 'Security parent cycle' USING ERRCODE='23514'; END IF;
 END IF;
 RETURN NEW;
END $$;

SET default_tablespace = '';

SET default_table_access_method = heap;

--
-- Name: agent_authorization_codes; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.agent_authorization_codes (
    code_hash text NOT NULL,
    connection_id uuid NOT NULL,
    client_id text NOT NULL,
    redirect_uri text NOT NULL,
    resource text NOT NULL,
    code_challenge text NOT NULL,
    expires_at timestamp with time zone DEFAULT (now() + '00:05:00'::interval) NOT NULL
);
ALTER TABLE ONLY public.agent_authorization_codes ALTER COLUMN code_hash SET (pg_attver=46116192);
ALTER TABLE ONLY public.agent_authorization_codes ALTER COLUMN connection_id SET (pg_attver=46116192);
ALTER TABLE ONLY public.agent_authorization_codes ALTER COLUMN client_id SET (pg_attver=46116192);
ALTER TABLE ONLY public.agent_authorization_codes ALTER COLUMN redirect_uri SET (pg_attver=46116192);
ALTER TABLE ONLY public.agent_authorization_codes ALTER COLUMN resource SET (pg_attver=46116192);
ALTER TABLE ONLY public.agent_authorization_codes ALTER COLUMN code_challenge SET (pg_attver=46116192);
ALTER TABLE ONLY public.agent_authorization_codes ALTER COLUMN expires_at SET (pg_attver=46116192);

--
-- Name: agent_connection_projects; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.agent_connection_projects (
    connection_id uuid NOT NULL,
    org_id uuid NOT NULL,
    project_id uuid NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY public.agent_connection_projects ALTER COLUMN connection_id SET (pg_attver=51885616);
ALTER TABLE ONLY public.agent_connection_projects ALTER COLUMN org_id SET (pg_attver=51885616);
ALTER TABLE ONLY public.agent_connection_projects ALTER COLUMN project_id SET (pg_attver=51885616);
ALTER TABLE ONLY public.agent_connection_projects ALTER COLUMN created_at SET (pg_attver=51885616);

--
-- Name: agent_connections; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.agent_connections (
    id uuid NOT NULL,
    actor_id uuid NOT NULL,
    org_id uuid NOT NULL,
    project_id uuid NOT NULL,
    client_id text NOT NULL,
    label text NOT NULL,
    token_hash text,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    expires_at timestamp with time zone NOT NULL,
    last_used_at timestamp with time zone,
    revoked_at timestamp with time zone,
    agent_kit_declined_at timestamp with time zone
);
ALTER TABLE ONLY public.agent_connections ALTER COLUMN id SET (pg_attver=46095064);
ALTER TABLE ONLY public.agent_connections ALTER COLUMN actor_id SET (pg_attver=46095064);
ALTER TABLE ONLY public.agent_connections ALTER COLUMN org_id SET (pg_attver=46095064);
ALTER TABLE ONLY public.agent_connections ALTER COLUMN project_id SET (pg_attver=46095064);
ALTER TABLE ONLY public.agent_connections ALTER COLUMN client_id SET (pg_attver=46095064);
ALTER TABLE ONLY public.agent_connections ALTER COLUMN label SET (pg_attver=46095064);
ALTER TABLE ONLY public.agent_connections ALTER COLUMN token_hash SET (pg_attver=46095064);
ALTER TABLE ONLY public.agent_connections ALTER COLUMN created_at SET (pg_attver=46095064);
ALTER TABLE ONLY public.agent_connections ALTER COLUMN expires_at SET (pg_attver=46095064);
ALTER TABLE ONLY public.agent_connections ALTER COLUMN last_used_at SET (pg_attver=46095064);
ALTER TABLE ONLY public.agent_connections ALTER COLUMN revoked_at SET (pg_attver=46095064);
ALTER TABLE ONLY public.agent_connections ALTER COLUMN agent_kit_declined_at SET (pg_attver=54954224);

--
-- Name: agent_conversation_outputs; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.agent_conversation_outputs (
    conversation_id uuid NOT NULL,
    kind text NOT NULL,
    target_id uuid NOT NULL,
    title text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT agent_conversation_outputs_kind_check CHECK ((kind = ANY (ARRAY['thread'::text, 'document'::text]))),
    CONSTRAINT agent_conversation_outputs_title_check CHECK (((char_length(title) >= 1) AND (char_length(title) <= 300)))
);
ALTER TABLE ONLY public.agent_conversation_outputs ALTER COLUMN conversation_id SET (pg_attver=53831544);
ALTER TABLE ONLY public.agent_conversation_outputs ALTER COLUMN kind SET (pg_attver=53831544);
ALTER TABLE ONLY public.agent_conversation_outputs ALTER COLUMN target_id SET (pg_attver=53831544);
ALTER TABLE ONLY public.agent_conversation_outputs ALTER COLUMN title SET (pg_attver=53831544);
ALTER TABLE ONLY public.agent_conversation_outputs ALTER COLUMN created_at SET (pg_attver=53831544);

--
-- Name: agent_conversations; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.agent_conversations (
    id uuid NOT NULL,
    org_id uuid NOT NULL,
    thread_id uuid,
    project_id uuid,
    creator_id uuid NOT NULL,
    creation_operation text NOT NULL,
    harness_session_id text,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    application_id text DEFAULT 'branch-agent'::text NOT NULL,
    runtime_url text,
    application_revision text,
    execution_tenant text,
    execution_project text,
    isolated boolean DEFAULT false NOT NULL,
    title text,
    title_source text,
    started_by text DEFAULT 'studio'::text NOT NULL,
    started_client text,
    coding_agent text
);
ALTER TABLE ONLY public.agent_conversations ALTER COLUMN id SET (pg_attver=46344480);
ALTER TABLE ONLY public.agent_conversations ALTER COLUMN org_id SET (pg_attver=46344480);
ALTER TABLE ONLY public.agent_conversations ALTER COLUMN thread_id SET (pg_attver=46344480);
ALTER TABLE ONLY public.agent_conversations ALTER COLUMN project_id SET (pg_attver=46344480);
ALTER TABLE ONLY public.agent_conversations ALTER COLUMN creator_id SET (pg_attver=46344480);
ALTER TABLE ONLY public.agent_conversations ALTER COLUMN creation_operation SET (pg_attver=46344480);
ALTER TABLE ONLY public.agent_conversations ALTER COLUMN harness_session_id SET (pg_attver=46344480);
ALTER TABLE ONLY public.agent_conversations ALTER COLUMN created_at SET (pg_attver=46344480);
ALTER TABLE ONLY public.agent_conversations ALTER COLUMN application_id SET (pg_attver=46344480);
ALTER TABLE ONLY public.agent_conversations ALTER COLUMN runtime_url SET (pg_attver=46344480);
ALTER TABLE ONLY public.agent_conversations ALTER COLUMN application_revision SET (pg_attver=46344480);
ALTER TABLE ONLY public.agent_conversations ALTER COLUMN execution_tenant SET (pg_attver=46344480);
ALTER TABLE ONLY public.agent_conversations ALTER COLUMN execution_project SET (pg_attver=46344480);
ALTER TABLE ONLY public.agent_conversations ALTER COLUMN isolated SET (pg_attver=46344480);
ALTER TABLE ONLY public.agent_conversations ALTER COLUMN title SET (pg_attver=53816920);
ALTER TABLE ONLY public.agent_conversations ALTER COLUMN title_source SET (pg_attver=53817360);
ALTER TABLE ONLY public.agent_conversations ALTER COLUMN started_by SET (pg_attver=53817888);
ALTER TABLE ONLY public.agent_conversations ALTER COLUMN started_client SET (pg_attver=53819176);
ALTER TABLE ONLY public.agent_conversations ALTER COLUMN coding_agent SET (pg_attver=54408080);

--
-- Name: agent_oauth_registrations; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.agent_oauth_registrations (
    client_id text NOT NULL,
    name text NOT NULL,
    redirect_uris text[] NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    last_used_at timestamp with time zone,
    expires_at timestamp with time zone NOT NULL,
    fetched_at timestamp with time zone,
    CONSTRAINT agent_oauth_registrations_name_check CHECK (((char_length(name) >= 1) AND (char_length(name) <= 100))),
    CONSTRAINT agent_oauth_registrations_redirect_uris_check CHECK (((cardinality(redirect_uris) >= 1) AND (cardinality(redirect_uris) <= 10)))
);
ALTER TABLE ONLY public.agent_oauth_registrations ALTER COLUMN client_id SET (pg_attver=49801688);
ALTER TABLE ONLY public.agent_oauth_registrations ALTER COLUMN name SET (pg_attver=49801688);
ALTER TABLE ONLY public.agent_oauth_registrations ALTER COLUMN redirect_uris SET (pg_attver=49801688);
ALTER TABLE ONLY public.agent_oauth_registrations ALTER COLUMN created_at SET (pg_attver=49801688);
ALTER TABLE ONLY public.agent_oauth_registrations ALTER COLUMN last_used_at SET (pg_attver=49801688);
ALTER TABLE ONLY public.agent_oauth_registrations ALTER COLUMN expires_at SET (pg_attver=49801688);
ALTER TABLE ONLY public.agent_oauth_registrations ALTER COLUMN fetched_at SET (pg_attver=51999264);

--
-- Name: agent_principals; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.agent_principals (
    id uuid NOT NULL,
    org_id uuid NOT NULL,
    project_id uuid NOT NULL,
    resource_id uuid NOT NULL,
    kind text NOT NULL,
    issuer text NOT NULL,
    subject text NOT NULL,
    state text DEFAULT 'pending'::text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT agent_principals_kind_check CHECK ((kind = ANY (ARRAY['discovery'::text, 'delivery'::text]))),
    CONSTRAINT agent_principals_state_check CHECK ((state = ANY (ARRAY['pending'::text, 'active'::text, 'revoked'::text])))
);
ALTER TABLE ONLY public.agent_principals ALTER COLUMN id SET (pg_attver=49717072);
ALTER TABLE ONLY public.agent_principals ALTER COLUMN org_id SET (pg_attver=49717072);
ALTER TABLE ONLY public.agent_principals ALTER COLUMN project_id SET (pg_attver=49717072);
ALTER TABLE ONLY public.agent_principals ALTER COLUMN resource_id SET (pg_attver=49717072);
ALTER TABLE ONLY public.agent_principals ALTER COLUMN kind SET (pg_attver=49717072);
ALTER TABLE ONLY public.agent_principals ALTER COLUMN issuer SET (pg_attver=49717072);
ALTER TABLE ONLY public.agent_principals ALTER COLUMN subject SET (pg_attver=49717072);
ALTER TABLE ONLY public.agent_principals ALTER COLUMN state SET (pg_attver=49717072);
ALTER TABLE ONLY public.agent_principals ALTER COLUMN created_at SET (pg_attver=49717072);

--
-- Name: agent_token_bindings; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.agent_token_bindings (
    token_sha256 text NOT NULL,
    agent_principal_id uuid NOT NULL,
    binding_id uuid NOT NULL,
    generation bigint NOT NULL,
    expires_at timestamp with time zone NOT NULL,
    CONSTRAINT agent_token_bindings_generation_check CHECK ((generation > 0)),
    CONSTRAINT agent_token_bindings_token_sha256_check CHECK ((token_sha256 ~ '^[0-9a-f]{64}$'::text))
);
ALTER TABLE ONLY public.agent_token_bindings ALTER COLUMN token_sha256 SET (pg_attver=49772880);
ALTER TABLE ONLY public.agent_token_bindings ALTER COLUMN agent_principal_id SET (pg_attver=49772880);
ALTER TABLE ONLY public.agent_token_bindings ALTER COLUMN binding_id SET (pg_attver=49772880);
ALTER TABLE ONLY public.agent_token_bindings ALTER COLUMN generation SET (pg_attver=49772880);
ALTER TABLE ONLY public.agent_token_bindings ALTER COLUMN expires_at SET (pg_attver=49772880);

--
-- Name: alert_destinations; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.alert_destinations (
    id uuid NOT NULL,
    actor_id uuid NOT NULL,
    name text NOT NULL,
    url text NOT NULL,
    headers jsonb DEFAULT '{}'::jsonb NOT NULL,
    body_template jsonb,
    signing_secret text NOT NULL,
    request_hash text NOT NULL,
    revision bigint DEFAULT 1 NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY public.alert_destinations ALTER COLUMN id SET (pg_attver=52217880);
ALTER TABLE ONLY public.alert_destinations ALTER COLUMN actor_id SET (pg_attver=52217880);
ALTER TABLE ONLY public.alert_destinations ALTER COLUMN name SET (pg_attver=52217880);
ALTER TABLE ONLY public.alert_destinations ALTER COLUMN url SET (pg_attver=52217880);
ALTER TABLE ONLY public.alert_destinations ALTER COLUMN headers SET (pg_attver=52217880);
ALTER TABLE ONLY public.alert_destinations ALTER COLUMN body_template SET (pg_attver=52217880);
ALTER TABLE ONLY public.alert_destinations ALTER COLUMN signing_secret SET (pg_attver=52217880);
ALTER TABLE ONLY public.alert_destinations ALTER COLUMN request_hash SET (pg_attver=52217880);
ALTER TABLE ONLY public.alert_destinations ALTER COLUMN revision SET (pg_attver=52217880);
ALTER TABLE ONLY public.alert_destinations ALTER COLUMN created_at SET (pg_attver=52217880);
ALTER TABLE ONLY public.alert_destinations ALTER COLUMN updated_at SET (pg_attver=52217880);

--
-- Name: app_secrets; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.app_secrets (
    id uuid NOT NULL,
    owner_id uuid NOT NULL,
    key_id text NOT NULL,
    nonce bytea NOT NULL,
    ciphertext bytea NOT NULL,
    moved_from text,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT app_secrets_ciphertext_check CHECK (((octet_length(ciphertext) >= 16) AND (octet_length(ciphertext) <= 65552))),
    CONSTRAINT app_secrets_key_id_check CHECK ((key_id ~ '^[A-Za-z0-9-]{1,32}$'::text)),
    CONSTRAINT app_secrets_moved_from_check CHECK (((char_length(moved_from) >= 1) AND (char_length(moved_from) <= 256))),
    CONSTRAINT app_secrets_nonce_check CHECK ((octet_length(nonce) = 12))
);
ALTER TABLE ONLY public.app_secrets ALTER COLUMN id SET (pg_attver=54822008);
ALTER TABLE ONLY public.app_secrets ALTER COLUMN owner_id SET (pg_attver=54822008);
ALTER TABLE ONLY public.app_secrets ALTER COLUMN key_id SET (pg_attver=54822008);
ALTER TABLE ONLY public.app_secrets ALTER COLUMN nonce SET (pg_attver=54822008);
ALTER TABLE ONLY public.app_secrets ALTER COLUMN ciphertext SET (pg_attver=54822008);
ALTER TABLE ONLY public.app_secrets ALTER COLUMN moved_from SET (pg_attver=54822008);
ALTER TABLE ONLY public.app_secrets ALTER COLUMN created_at SET (pg_attver=54822008);

--
-- Name: audit_events; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.audit_events (
    id bigint NOT NULL,
    org_id uuid NOT NULL,
    actor_id uuid,
    resource_id uuid,
    action text NOT NULL,
    data jsonb DEFAULT '{}'::jsonb NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY public.audit_events ALTER COLUMN id SET (pg_attver=45759528);
ALTER TABLE ONLY public.audit_events ALTER COLUMN org_id SET (pg_attver=45759528);
ALTER TABLE ONLY public.audit_events ALTER COLUMN actor_id SET (pg_attver=45759528);
ALTER TABLE ONLY public.audit_events ALTER COLUMN resource_id SET (pg_attver=45759528);
ALTER TABLE ONLY public.audit_events ALTER COLUMN action SET (pg_attver=45759528);
ALTER TABLE ONLY public.audit_events ALTER COLUMN data SET (pg_attver=45759528);
ALTER TABLE ONLY public.audit_events ALTER COLUMN created_at SET (pg_attver=45759528);

--
-- Name: audit_events_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.audit_events_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

--
-- Name: audit_events_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.audit_events_id_seq OWNED BY public.audit_events.id;

--
-- Name: authz_grant_lineage; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.authz_grant_lineage (
    grant_id uuid NOT NULL,
    org_id uuid NOT NULL,
    issuer_id uuid NOT NULL,
    authority_resource_id uuid NOT NULL,
    required_actions text[] NOT NULL,
    require_delegable boolean DEFAULT true NOT NULL,
    require_manage_access boolean DEFAULT true NOT NULL
);
ALTER TABLE ONLY public.authz_grant_lineage ALTER COLUMN grant_id SET (pg_attver=45884368);
ALTER TABLE ONLY public.authz_grant_lineage ALTER COLUMN org_id SET (pg_attver=45884368);
ALTER TABLE ONLY public.authz_grant_lineage ALTER COLUMN issuer_id SET (pg_attver=45884368);
ALTER TABLE ONLY public.authz_grant_lineage ALTER COLUMN authority_resource_id SET (pg_attver=45884368);
ALTER TABLE ONLY public.authz_grant_lineage ALTER COLUMN required_actions SET (pg_attver=45884368);
ALTER TABLE ONLY public.authz_grant_lineage ALTER COLUMN require_delegable SET (pg_attver=45884368);
ALTER TABLE ONLY public.authz_grant_lineage ALTER COLUMN require_manage_access SET (pg_attver=45884368);

--
-- Name: authz_grants; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.authz_grants (
    id uuid NOT NULL,
    org_id uuid NOT NULL,
    resource_id uuid NOT NULL,
    subject_type text NOT NULL,
    subject_id uuid NOT NULL,
    role_id uuid NOT NULL,
    effect text NOT NULL,
    delegable boolean DEFAULT false NOT NULL,
    source text DEFAULT 'explicit'::text NOT NULL,
    expires_at timestamp with time zone,
    CONSTRAINT authz_grants_effect_check CHECK ((effect = ANY (ARRAY['allow'::text, 'deny'::text]))),
    CONSTRAINT authz_grants_subject_type_check CHECK ((subject_type = ANY (ARRAY['user'::text, 'group'::text])))
);
ALTER TABLE ONLY public.authz_grants ALTER COLUMN id SET (pg_attver=45836184);
ALTER TABLE ONLY public.authz_grants ALTER COLUMN org_id SET (pg_attver=45836184);
ALTER TABLE ONLY public.authz_grants ALTER COLUMN resource_id SET (pg_attver=45836184);
ALTER TABLE ONLY public.authz_grants ALTER COLUMN subject_type SET (pg_attver=45836184);
ALTER TABLE ONLY public.authz_grants ALTER COLUMN subject_id SET (pg_attver=45836184);
ALTER TABLE ONLY public.authz_grants ALTER COLUMN role_id SET (pg_attver=45836184);
ALTER TABLE ONLY public.authz_grants ALTER COLUMN effect SET (pg_attver=45836184);
ALTER TABLE ONLY public.authz_grants ALTER COLUMN delegable SET (pg_attver=45836184);
ALTER TABLE ONLY public.authz_grants ALTER COLUMN source SET (pg_attver=45836184);
ALTER TABLE ONLY public.authz_grants ALTER COLUMN expires_at SET (pg_attver=45836184);

--
-- Name: authz_group_members; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.authz_group_members (
    org_id uuid NOT NULL,
    group_id uuid NOT NULL,
    user_id uuid NOT NULL
);
ALTER TABLE ONLY public.authz_group_members ALTER COLUMN org_id SET (pg_attver=45825296);
ALTER TABLE ONLY public.authz_group_members ALTER COLUMN group_id SET (pg_attver=45825296);
ALTER TABLE ONLY public.authz_group_members ALTER COLUMN user_id SET (pg_attver=45825296);

--
-- Name: authz_groups; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.authz_groups (
    id uuid NOT NULL,
    org_id uuid NOT NULL,
    name text NOT NULL
);
ALTER TABLE ONLY public.authz_groups ALTER COLUMN id SET (pg_attver=45805656);
ALTER TABLE ONLY public.authz_groups ALTER COLUMN org_id SET (pg_attver=45805656);
ALTER TABLE ONLY public.authz_groups ALTER COLUMN name SET (pg_attver=45805656);

--
-- Name: authz_invalidation_outbox; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.authz_invalidation_outbox (
    id bigint NOT NULL,
    org_id uuid NOT NULL,
    revision bigint NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY public.authz_invalidation_outbox ALTER COLUMN id SET (pg_attver=45874784);
ALTER TABLE ONLY public.authz_invalidation_outbox ALTER COLUMN org_id SET (pg_attver=45874784);
ALTER TABLE ONLY public.authz_invalidation_outbox ALTER COLUMN revision SET (pg_attver=45874784);
ALTER TABLE ONLY public.authz_invalidation_outbox ALTER COLUMN created_at SET (pg_attver=45874784);

--
-- Name: authz_invalidation_outbox_id_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.authz_invalidation_outbox_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

--
-- Name: authz_invalidation_outbox_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.authz_invalidation_outbox_id_seq OWNED BY public.authz_invalidation_outbox.id;

--
-- Name: authz_roles; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.authz_roles (
    id uuid NOT NULL,
    org_id uuid NOT NULL,
    name text NOT NULL,
    actions text[] NOT NULL,
    builtin boolean DEFAULT false NOT NULL,
    tier smallint,
    CONSTRAINT authz_roles_tier_check CHECK ((tier = ANY (ARRAY[1, 2, 3])))
);
ALTER TABLE ONLY public.authz_roles ALTER COLUMN id SET (pg_attver=45779552);
ALTER TABLE ONLY public.authz_roles ALTER COLUMN org_id SET (pg_attver=45779552);
ALTER TABLE ONLY public.authz_roles ALTER COLUMN name SET (pg_attver=45779552);
ALTER TABLE ONLY public.authz_roles ALTER COLUMN actions SET (pg_attver=45779552);
ALTER TABLE ONLY public.authz_roles ALTER COLUMN builtin SET (pg_attver=45779552);
ALTER TABLE ONLY public.authz_roles ALTER COLUMN tier SET (pg_attver=52451496);

--
-- Name: backend_acceptances; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.backend_acceptances (
    thread_id uuid NOT NULL,
    operation_id text NOT NULL,
    actor_id uuid NOT NULL,
    checkpoint jsonb NOT NULL,
    preview jsonb NOT NULL,
    artifact_versions jsonb NOT NULL,
    policy_revision bigint NOT NULL,
    proof jsonb NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY public.backend_acceptances ALTER COLUMN thread_id SET (pg_attver=46429128);
ALTER TABLE ONLY public.backend_acceptances ALTER COLUMN operation_id SET (pg_attver=46429128);
ALTER TABLE ONLY public.backend_acceptances ALTER COLUMN actor_id SET (pg_attver=46429128);
ALTER TABLE ONLY public.backend_acceptances ALTER COLUMN checkpoint SET (pg_attver=46429128);
ALTER TABLE ONLY public.backend_acceptances ALTER COLUMN preview SET (pg_attver=46429128);
ALTER TABLE ONLY public.backend_acceptances ALTER COLUMN artifact_versions SET (pg_attver=46429128);
ALTER TABLE ONLY public.backend_acceptances ALTER COLUMN policy_revision SET (pg_attver=46429128);
ALTER TABLE ONLY public.backend_acceptances ALTER COLUMN proof SET (pg_attver=46429128);
ALTER TABLE ONLY public.backend_acceptances ALTER COLUMN created_at SET (pg_attver=46429128);

--
-- Name: backend_operations; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.backend_operations (
    org_id uuid NOT NULL,
    resource_id uuid NOT NULL,
    actor_id uuid NOT NULL,
    operation_id text NOT NULL,
    action text NOT NULL,
    request_hash text NOT NULL,
    request jsonb NOT NULL,
    result jsonb,
    state text NOT NULL,
    lease_until timestamp with time zone,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT backend_operations_state_check CHECK ((state = ANY (ARRAY['pending'::text, 'dispatching'::text, 'unknown'::text, 'complete'::text, 'rejected'::text])))
);
ALTER TABLE ONLY public.backend_operations ALTER COLUMN org_id SET (pg_attver=46370128);
ALTER TABLE ONLY public.backend_operations ALTER COLUMN resource_id SET (pg_attver=46370128);
ALTER TABLE ONLY public.backend_operations ALTER COLUMN actor_id SET (pg_attver=46370128);
ALTER TABLE ONLY public.backend_operations ALTER COLUMN operation_id SET (pg_attver=46370128);
ALTER TABLE ONLY public.backend_operations ALTER COLUMN action SET (pg_attver=46370128);
ALTER TABLE ONLY public.backend_operations ALTER COLUMN request_hash SET (pg_attver=46370128);
ALTER TABLE ONLY public.backend_operations ALTER COLUMN request SET (pg_attver=46370128);
ALTER TABLE ONLY public.backend_operations ALTER COLUMN result SET (pg_attver=46370128);
ALTER TABLE ONLY public.backend_operations ALTER COLUMN state SET (pg_attver=46370128);
ALTER TABLE ONLY public.backend_operations ALTER COLUMN lease_until SET (pg_attver=46370128);
ALTER TABLE ONLY public.backend_operations ALTER COLUMN updated_at SET (pg_attver=46370128);

--
-- Name: backend_runs; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.backend_runs (
    thread_id uuid NOT NULL,
    org_id uuid NOT NULL,
    project_id uuid NOT NULL,
    run_id text NOT NULL,
    submission_operation text NOT NULL,
    evidence jsonb DEFAULT '{}'::jsonb NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY public.backend_runs ALTER COLUMN thread_id SET (pg_attver=46390728);
ALTER TABLE ONLY public.backend_runs ALTER COLUMN org_id SET (pg_attver=46390728);
ALTER TABLE ONLY public.backend_runs ALTER COLUMN project_id SET (pg_attver=46390728);
ALTER TABLE ONLY public.backend_runs ALTER COLUMN run_id SET (pg_attver=46390728);
ALTER TABLE ONLY public.backend_runs ALTER COLUMN submission_operation SET (pg_attver=46390728);
ALTER TABLE ONLY public.backend_runs ALTER COLUMN evidence SET (pg_attver=46390728);
ALTER TABLE ONLY public.backend_runs ALTER COLUMN updated_at SET (pg_attver=46390728);

--
-- Name: backend_submissions; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.backend_submissions (
    thread_id uuid NOT NULL,
    actor_id uuid NOT NULL,
    operation_id text NOT NULL,
    objective text NOT NULL,
    artifact_versions jsonb NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY public.backend_submissions ALTER COLUMN thread_id SET (pg_attver=46409872);
ALTER TABLE ONLY public.backend_submissions ALTER COLUMN actor_id SET (pg_attver=46409872);
ALTER TABLE ONLY public.backend_submissions ALTER COLUMN operation_id SET (pg_attver=46409872);
ALTER TABLE ONLY public.backend_submissions ALTER COLUMN objective SET (pg_attver=46409872);
ALTER TABLE ONLY public.backend_submissions ALTER COLUMN artifact_versions SET (pg_attver=46409872);
ALTER TABLE ONLY public.backend_submissions ALTER COLUMN created_at SET (pg_attver=46409872);

--
-- Name: browser_bootstraps; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.browser_bootstraps (
    user_id uuid NOT NULL,
    initialized_at timestamp with time zone DEFAULT now() NOT NULL,
    org_id uuid
);
ALTER TABLE ONLY public.browser_bootstraps ALTER COLUMN user_id SET (pg_attver=45960648);
ALTER TABLE ONLY public.browser_bootstraps ALTER COLUMN initialized_at SET (pg_attver=45960648);
ALTER TABLE ONLY public.browser_bootstraps ALTER COLUMN org_id SET (pg_attver=45960648);

--
-- Name: browser_invitations; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.browser_invitations (
    id uuid NOT NULL,
    google_subject text NOT NULL,
    org_id uuid NOT NULL,
    name text,
    email text,
    expires_at timestamp with time zone,
    revoked_at timestamp with time zone,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY public.browser_invitations ALTER COLUMN id SET (pg_attver=45942552);
ALTER TABLE ONLY public.browser_invitations ALTER COLUMN google_subject SET (pg_attver=45942552);
ALTER TABLE ONLY public.browser_invitations ALTER COLUMN org_id SET (pg_attver=45942552);
ALTER TABLE ONLY public.browser_invitations ALTER COLUMN name SET (pg_attver=45942552);
ALTER TABLE ONLY public.browser_invitations ALTER COLUMN email SET (pg_attver=45942552);
ALTER TABLE ONLY public.browser_invitations ALTER COLUMN expires_at SET (pg_attver=45942552);
ALTER TABLE ONLY public.browser_invitations ALTER COLUMN revoked_at SET (pg_attver=45942552);
ALTER TABLE ONLY public.browser_invitations ALTER COLUMN created_at SET (pg_attver=45942552);

--
-- Name: browser_logins; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.browser_logins (
    state_hash text NOT NULL,
    binding_hash text NOT NULL,
    nonce text NOT NULL,
    verifier text NOT NULL,
    expires_at timestamp with time zone NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    return_path text
);
ALTER TABLE ONLY public.browser_logins ALTER COLUMN state_hash SET (pg_attver=45902464);
ALTER TABLE ONLY public.browser_logins ALTER COLUMN binding_hash SET (pg_attver=45902464);
ALTER TABLE ONLY public.browser_logins ALTER COLUMN nonce SET (pg_attver=45902464);
ALTER TABLE ONLY public.browser_logins ALTER COLUMN verifier SET (pg_attver=45902464);
ALTER TABLE ONLY public.browser_logins ALTER COLUMN expires_at SET (pg_attver=45902464);
ALTER TABLE ONLY public.browser_logins ALTER COLUMN created_at SET (pg_attver=45902464);
ALTER TABLE ONLY public.browser_logins ALTER COLUMN return_path SET (pg_attver=49822640);

--
-- Name: browser_sessions; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.browser_sessions (
    id uuid NOT NULL,
    user_id uuid NOT NULL,
    session_hash text NOT NULL,
    csrf_token text NOT NULL,
    login_kind text NOT NULL,
    expires_at timestamp with time zone NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    federation_identity uuid,
    identity_id uuid,
    provider_session_id text,
    provider_verified_at timestamp with time zone,
    authentication_time timestamp with time zone,
    CONSTRAINT browser_sessions_login_kind_check CHECK ((login_kind = ANY (ARRAY['google'::text, 'smoke'::text, 'federation'::text, 'tenant'::text, 'local'::text, 'oidc'::text, 'recovery'::text])))
);
ALTER TABLE ONLY public.browser_sessions ALTER COLUMN id SET (pg_attver=45918632);
ALTER TABLE ONLY public.browser_sessions ALTER COLUMN user_id SET (pg_attver=45918632);
ALTER TABLE ONLY public.browser_sessions ALTER COLUMN session_hash SET (pg_attver=45918632);
ALTER TABLE ONLY public.browser_sessions ALTER COLUMN csrf_token SET (pg_attver=45918632);
ALTER TABLE ONLY public.browser_sessions ALTER COLUMN login_kind SET (pg_attver=45918632);
ALTER TABLE ONLY public.browser_sessions ALTER COLUMN expires_at SET (pg_attver=45918632);
ALTER TABLE ONLY public.browser_sessions ALTER COLUMN created_at SET (pg_attver=45918632);
ALTER TABLE ONLY public.browser_sessions ALTER COLUMN federation_identity SET (pg_attver=45918632);
ALTER TABLE ONLY public.browser_sessions ALTER COLUMN identity_id SET (pg_attver=49570640);
ALTER TABLE ONLY public.browser_sessions ALTER COLUMN provider_session_id SET (pg_attver=49575104);
ALTER TABLE ONLY public.browser_sessions ALTER COLUMN provider_verified_at SET (pg_attver=49575552);
ALTER TABLE ONLY public.browser_sessions ALTER COLUMN authentication_time SET (pg_attver=49576008);

--
-- Name: build_connection_projects; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.build_connection_projects (
    connection_id uuid NOT NULL,
    project_id uuid NOT NULL
);
ALTER TABLE ONLY public.build_connection_projects ALTER COLUMN connection_id SET (pg_attver=52361224);
ALTER TABLE ONLY public.build_connection_projects ALTER COLUMN project_id SET (pg_attver=52361224);

--
-- Name: business_units; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.business_units (
    id uuid NOT NULL,
    org_id uuid NOT NULL,
    parent_id uuid,
    name text NOT NULL
);
ALTER TABLE ONLY public.business_units ALTER COLUMN id SET (pg_attver=45666848);
ALTER TABLE ONLY public.business_units ALTER COLUMN org_id SET (pg_attver=45666848);
ALTER TABLE ONLY public.business_units ALTER COLUMN parent_id SET (pg_attver=45666848);
ALTER TABLE ONLY public.business_units ALTER COLUMN name SET (pg_attver=45666848);

--
-- Name: chat_ambient_messages; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.chat_ambient_messages (
    install_id uuid NOT NULL,
    event_id text NOT NULL,
    conversation_id text NOT NULL,
    thread_id text NOT NULL,
    message_id text NOT NULL,
    external_user_id text NOT NULL,
    text text NOT NULL,
    received_at timestamp with time zone DEFAULT now() NOT NULL,
    decided_at timestamp with time zone,
    files jsonb DEFAULT '[]'::jsonb NOT NULL,
    CONSTRAINT chat_ambient_messages_conversation_id_check CHECK (((char_length(conversation_id) >= 1) AND (char_length(conversation_id) <= 512))),
    CONSTRAINT chat_ambient_messages_event_id_check CHECK (((char_length(event_id) >= 1) AND (char_length(event_id) <= 512))),
    CONSTRAINT chat_ambient_messages_external_user_id_check CHECK (((char_length(external_user_id) >= 1) AND (char_length(external_user_id) <= 512))),
    CONSTRAINT chat_ambient_messages_message_id_check CHECK (((char_length(message_id) >= 1) AND (char_length(message_id) <= 512))),
    CONSTRAINT chat_ambient_messages_text_check CHECK ((char_length(text) <= 40000)),
    CONSTRAINT chat_ambient_messages_thread_id_check CHECK (((char_length(thread_id) >= 1) AND (char_length(thread_id) <= 512)))
);
ALTER TABLE ONLY public.chat_ambient_messages ALTER COLUMN install_id SET (pg_attver=53033984);
ALTER TABLE ONLY public.chat_ambient_messages ALTER COLUMN event_id SET (pg_attver=53033984);
ALTER TABLE ONLY public.chat_ambient_messages ALTER COLUMN conversation_id SET (pg_attver=53033984);
ALTER TABLE ONLY public.chat_ambient_messages ALTER COLUMN thread_id SET (pg_attver=53033984);
ALTER TABLE ONLY public.chat_ambient_messages ALTER COLUMN message_id SET (pg_attver=53033984);
ALTER TABLE ONLY public.chat_ambient_messages ALTER COLUMN external_user_id SET (pg_attver=53033984);
ALTER TABLE ONLY public.chat_ambient_messages ALTER COLUMN text SET (pg_attver=53033984);
ALTER TABLE ONLY public.chat_ambient_messages ALTER COLUMN received_at SET (pg_attver=53033984);
ALTER TABLE ONLY public.chat_ambient_messages ALTER COLUMN decided_at SET (pg_attver=53033984);
ALTER TABLE ONLY public.chat_ambient_messages ALTER COLUMN files SET (pg_attver=54952592);

--
-- Name: chat_ambient_settings; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.chat_ambient_settings (
    org_id uuid NOT NULL,
    cooldown_minutes integer NOT NULL,
    updated_by uuid NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT chat_ambient_settings_cooldown_minutes_check CHECK (((cooldown_minutes >= 0) AND (cooldown_minutes <= 1440)))
);
ALTER TABLE ONLY public.chat_ambient_settings ALTER COLUMN org_id SET (pg_attver=53463600);
ALTER TABLE ONLY public.chat_ambient_settings ALTER COLUMN cooldown_minutes SET (pg_attver=53463600);
ALTER TABLE ONLY public.chat_ambient_settings ALTER COLUMN updated_by SET (pg_attver=53463600);
ALTER TABLE ONLY public.chat_ambient_settings ALTER COLUMN updated_at SET (pg_attver=53463600);

--
-- Name: chat_ask_audiences; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.chat_ask_audiences (
    org_id uuid NOT NULL,
    actor_id uuid NOT NULL,
    creation_operation text NOT NULL,
    audience uuid[] NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    external boolean DEFAULT true NOT NULL,
    fallback boolean DEFAULT true NOT NULL,
    CONSTRAINT chat_ask_audiences_audience_check CHECK ((cardinality(audience) <= 501)),
    CONSTRAINT chat_ask_audiences_creation_operation_check CHECK (((char_length(creation_operation) >= 1) AND (char_length(creation_operation) <= 256)))
);
ALTER TABLE ONLY public.chat_ask_audiences ALTER COLUMN org_id SET (pg_attver=53892064);
ALTER TABLE ONLY public.chat_ask_audiences ALTER COLUMN actor_id SET (pg_attver=53892064);
ALTER TABLE ONLY public.chat_ask_audiences ALTER COLUMN creation_operation SET (pg_attver=53892064);
ALTER TABLE ONLY public.chat_ask_audiences ALTER COLUMN audience SET (pg_attver=53892064);
ALTER TABLE ONLY public.chat_ask_audiences ALTER COLUMN updated_at SET (pg_attver=53892064);
ALTER TABLE ONLY public.chat_ask_audiences ALTER COLUMN external SET (pg_attver=54992216);
ALTER TABLE ONLY public.chat_ask_audiences ALTER COLUMN fallback SET (pg_attver=55227632);

--
-- Name: chat_ask_participants; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.chat_ask_participants (
    install_id uuid NOT NULL,
    conversation_id text NOT NULL,
    thread_id text NOT NULL,
    member_id uuid NOT NULL,
    external_user_id text NOT NULL,
    joined_via text NOT NULL,
    joined_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT chat_ask_participants_external_user_id_check CHECK (((char_length(external_user_id) >= 1) AND (char_length(external_user_id) <= 512))),
    CONSTRAINT chat_ask_participants_joined_via_check CHECK ((joined_via = ANY (ARRAY['originator'::text, 'mention'::text, 'addressed_reply'::text])))
);
ALTER TABLE ONLY public.chat_ask_participants ALTER COLUMN install_id SET (pg_attver=53783064);
ALTER TABLE ONLY public.chat_ask_participants ALTER COLUMN conversation_id SET (pg_attver=53783064);
ALTER TABLE ONLY public.chat_ask_participants ALTER COLUMN thread_id SET (pg_attver=53783064);
ALTER TABLE ONLY public.chat_ask_participants ALTER COLUMN member_id SET (pg_attver=53783064);
ALTER TABLE ONLY public.chat_ask_participants ALTER COLUMN external_user_id SET (pg_attver=53783064);
ALTER TABLE ONLY public.chat_ask_participants ALTER COLUMN joined_via SET (pg_attver=53783064);
ALTER TABLE ONLY public.chat_ask_participants ALTER COLUMN joined_at SET (pg_attver=53783064);

--
-- Name: chat_asks; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.chat_asks (
    install_id uuid NOT NULL,
    conversation_id text NOT NULL,
    thread_id text NOT NULL,
    link_id uuid NOT NULL,
    invocation_id uuid NOT NULL,
    last_event_id text NOT NULL,
    state text DEFAULT 'working'::text NOT NULL,
    next_check_at timestamp with time zone DEFAULT now() NOT NULL,
    started_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    stopped_at timestamp with time zone,
    CONSTRAINT chat_asks_conversation_id_check CHECK (((char_length(conversation_id) >= 1) AND (char_length(conversation_id) <= 512))),
    CONSTRAINT chat_asks_last_event_id_check CHECK (((char_length(last_event_id) >= 1) AND (char_length(last_event_id) <= 512))),
    CONSTRAINT chat_asks_state_check CHECK ((state = ANY (ARRAY['working'::text, 'waiting'::text, 'posting'::text, 'answered'::text, 'failed'::text]))),
    CONSTRAINT chat_asks_thread_id_check CHECK (((char_length(thread_id) >= 1) AND (char_length(thread_id) <= 512)))
);
ALTER TABLE ONLY public.chat_asks ALTER COLUMN install_id SET (pg_attver=52648592);
ALTER TABLE ONLY public.chat_asks ALTER COLUMN conversation_id SET (pg_attver=52648592);
ALTER TABLE ONLY public.chat_asks ALTER COLUMN thread_id SET (pg_attver=52648592);
ALTER TABLE ONLY public.chat_asks ALTER COLUMN link_id SET (pg_attver=52648592);
ALTER TABLE ONLY public.chat_asks ALTER COLUMN invocation_id SET (pg_attver=52648592);
ALTER TABLE ONLY public.chat_asks ALTER COLUMN last_event_id SET (pg_attver=52648592);
ALTER TABLE ONLY public.chat_asks ALTER COLUMN state SET (pg_attver=52648592);
ALTER TABLE ONLY public.chat_asks ALTER COLUMN next_check_at SET (pg_attver=52648592);
ALTER TABLE ONLY public.chat_asks ALTER COLUMN started_at SET (pg_attver=52648592);
ALTER TABLE ONLY public.chat_asks ALTER COLUMN updated_at SET (pg_attver=52648592);
ALTER TABLE ONLY public.chat_asks ALTER COLUMN stopped_at SET (pg_attver=53491216);

--
-- Name: chat_channel_notices; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.chat_channel_notices (
    install_id uuid NOT NULL,
    conversation_id text NOT NULL,
    posted_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT chat_channel_notices_conversation_id_check CHECK (((char_length(conversation_id) >= 1) AND (char_length(conversation_id) <= 512)))
);
ALTER TABLE ONLY public.chat_channel_notices ALTER COLUMN install_id SET (pg_attver=53716640);
ALTER TABLE ONLY public.chat_channel_notices ALTER COLUMN conversation_id SET (pg_attver=53716640);
ALTER TABLE ONLY public.chat_channel_notices ALTER COLUMN posted_at SET (pg_attver=53716640);

--
-- Name: chat_channels; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.chat_channels (
    install_id uuid NOT NULL,
    conversation_id text NOT NULL,
    ambient text DEFAULT 'on'::text NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT chat_channels_conversation_id_check CHECK (((char_length(conversation_id) >= 1) AND (char_length(conversation_id) <= 512)))
);
ALTER TABLE ONLY public.chat_channels ALTER COLUMN install_id SET (pg_attver=53010216);
ALTER TABLE ONLY public.chat_channels ALTER COLUMN conversation_id SET (pg_attver=53010216);
ALTER TABLE ONLY public.chat_channels ALTER COLUMN ambient SET (pg_attver=53010216);
ALTER TABLE ONLY public.chat_channels ALTER COLUMN updated_at SET (pg_attver=53010216);

--
-- Name: chat_decision_labels; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.chat_decision_labels (
    decision_id uuid NOT NULL,
    label text NOT NULL,
    note text,
    labelled_by uuid,
    labelled_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT chat_decision_labels_label_check CHECK ((label = ANY (ARRAY['helpful'::text, 'not_helpful'::text, 'should_have_posted'::text, 'correct_silence'::text]))),
    CONSTRAINT chat_decision_labels_note_check CHECK ((char_length(note) <= 1000))
);
ALTER TABLE ONLY public.chat_decision_labels ALTER COLUMN decision_id SET (pg_attver=53132600);
ALTER TABLE ONLY public.chat_decision_labels ALTER COLUMN label SET (pg_attver=53132600);
ALTER TABLE ONLY public.chat_decision_labels ALTER COLUMN note SET (pg_attver=53132600);
ALTER TABLE ONLY public.chat_decision_labels ALTER COLUMN labelled_by SET (pg_attver=53132600);
ALTER TABLE ONLY public.chat_decision_labels ALTER COLUMN labelled_at SET (pg_attver=53132600);

--
-- Name: chat_decision_providers; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.chat_decision_providers (
    id uuid NOT NULL,
    org_id uuid NOT NULL,
    project_id uuid,
    provider text NOT NULL,
    model text NOT NULL,
    endpoint text,
    secret_reference text,
    engage_threshold double precision,
    reply_threshold double precision,
    addressee_threshold double precision,
    updated_by uuid NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT chat_decision_providers_addressee_threshold_check CHECK (((addressee_threshold >= (0)::double precision) AND (addressee_threshold <= (1)::double precision))),
    CONSTRAINT chat_decision_providers_check CHECK (((provider = 'typesafe'::text) OR ((engage_threshold IS NOT NULL) AND (reply_threshold IS NOT NULL) AND (addressee_threshold IS NOT NULL)))),
    CONSTRAINT chat_decision_providers_endpoint_check CHECK (((char_length(endpoint) >= 1) AND (char_length(endpoint) <= 512))),
    CONSTRAINT chat_decision_providers_engage_threshold_check CHECK (((engage_threshold >= (0)::double precision) AND (engage_threshold <= (1)::double precision))),
    CONSTRAINT chat_decision_providers_model_check CHECK (((char_length(model) >= 1) AND (char_length(model) <= 256))),
    CONSTRAINT chat_decision_providers_provider_check CHECK ((provider = ANY (ARRAY['typesafe'::text, 'gemini'::text, 'openai'::text, 'azure_foundry'::text]))),
    CONSTRAINT chat_decision_providers_reply_threshold_check CHECK (((reply_threshold >= (0)::double precision) AND (reply_threshold <= (1)::double precision))),
    CONSTRAINT chat_decision_providers_secret_reference_check CHECK (((char_length(secret_reference) >= 1) AND (char_length(secret_reference) <= 256)))
);
ALTER TABLE ONLY public.chat_decision_providers ALTER COLUMN id SET (pg_attver=53159400);
ALTER TABLE ONLY public.chat_decision_providers ALTER COLUMN org_id SET (pg_attver=53159400);
ALTER TABLE ONLY public.chat_decision_providers ALTER COLUMN project_id SET (pg_attver=53159400);
ALTER TABLE ONLY public.chat_decision_providers ALTER COLUMN provider SET (pg_attver=53159400);
ALTER TABLE ONLY public.chat_decision_providers ALTER COLUMN model SET (pg_attver=53159400);
ALTER TABLE ONLY public.chat_decision_providers ALTER COLUMN endpoint SET (pg_attver=53159400);
ALTER TABLE ONLY public.chat_decision_providers ALTER COLUMN secret_reference SET (pg_attver=53159400);
ALTER TABLE ONLY public.chat_decision_providers ALTER COLUMN engage_threshold SET (pg_attver=53159400);
ALTER TABLE ONLY public.chat_decision_providers ALTER COLUMN reply_threshold SET (pg_attver=53159400);
ALTER TABLE ONLY public.chat_decision_providers ALTER COLUMN addressee_threshold SET (pg_attver=53159400);
ALTER TABLE ONLY public.chat_decision_providers ALTER COLUMN updated_by SET (pg_attver=53159400);
ALTER TABLE ONLY public.chat_decision_providers ALTER COLUMN created_at SET (pg_attver=53159400);
ALTER TABLE ONLY public.chat_decision_providers ALTER COLUMN updated_at SET (pg_attver=53159400);

--
-- Name: chat_decisions; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.chat_decisions (
    id uuid NOT NULL,
    install_id uuid NOT NULL,
    conversation_id text NOT NULL,
    thread_id text NOT NULL,
    last_event_id text NOT NULL,
    kind text NOT NULL,
    outcome text NOT NULL,
    should_engage boolean DEFAULT false NOT NULL,
    suggested_mode text,
    posted boolean DEFAULT false NOT NULL,
    provider text,
    model text,
    latency_ms bigint,
    input_tokens bigint,
    detail jsonb DEFAULT '{}'::jsonb NOT NULL,
    excerpt text,
    failure text,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    project_id uuid,
    cost_usd double precision,
    CONSTRAINT chat_decisions_conversation_id_check CHECK (((char_length(conversation_id) >= 1) AND (char_length(conversation_id) <= 512))),
    CONSTRAINT chat_decisions_cost_usd_check CHECK ((cost_usd >= (0)::double precision)),
    CONSTRAINT chat_decisions_excerpt_check CHECK ((char_length(excerpt) <= 8000)),
    CONSTRAINT chat_decisions_failure_check CHECK ((char_length(failure) <= 512)),
    CONSTRAINT chat_decisions_last_event_id_check CHECK (((char_length(last_event_id) >= 1) AND (char_length(last_event_id) <= 512))),
    CONSTRAINT chat_decisions_model_check CHECK ((char_length(model) <= 256)),
    CONSTRAINT chat_decisions_provider_check CHECK ((char_length(provider) <= 256)),
    CONSTRAINT chat_decisions_thread_id_check CHECK (((char_length(thread_id) >= 1) AND (char_length(thread_id) <= 512)))
);
ALTER TABLE ONLY public.chat_decisions ALTER COLUMN id SET (pg_attver=53074472);
ALTER TABLE ONLY public.chat_decisions ALTER COLUMN install_id SET (pg_attver=53074472);
ALTER TABLE ONLY public.chat_decisions ALTER COLUMN conversation_id SET (pg_attver=53074472);
ALTER TABLE ONLY public.chat_decisions ALTER COLUMN thread_id SET (pg_attver=53074472);
ALTER TABLE ONLY public.chat_decisions ALTER COLUMN last_event_id SET (pg_attver=53074472);
ALTER TABLE ONLY public.chat_decisions ALTER COLUMN kind SET (pg_attver=53074472);
ALTER TABLE ONLY public.chat_decisions ALTER COLUMN outcome SET (pg_attver=53074472);
ALTER TABLE ONLY public.chat_decisions ALTER COLUMN should_engage SET (pg_attver=53074472);
ALTER TABLE ONLY public.chat_decisions ALTER COLUMN suggested_mode SET (pg_attver=53074472);
ALTER TABLE ONLY public.chat_decisions ALTER COLUMN posted SET (pg_attver=53074472);
ALTER TABLE ONLY public.chat_decisions ALTER COLUMN provider SET (pg_attver=53074472);
ALTER TABLE ONLY public.chat_decisions ALTER COLUMN model SET (pg_attver=53074472);
ALTER TABLE ONLY public.chat_decisions ALTER COLUMN latency_ms SET (pg_attver=53074472);
ALTER TABLE ONLY public.chat_decisions ALTER COLUMN input_tokens SET (pg_attver=53074472);
ALTER TABLE ONLY public.chat_decisions ALTER COLUMN detail SET (pg_attver=53074472);
ALTER TABLE ONLY public.chat_decisions ALTER COLUMN excerpt SET (pg_attver=53074472);
ALTER TABLE ONLY public.chat_decisions ALTER COLUMN failure SET (pg_attver=53074472);
ALTER TABLE ONLY public.chat_decisions ALTER COLUMN created_at SET (pg_attver=53074472);
ALTER TABLE ONLY public.chat_decisions ALTER COLUMN project_id SET (pg_attver=53480384);
ALTER TABLE ONLY public.chat_decisions ALTER COLUMN cost_usd SET (pg_attver=53480824);

--
-- Name: chat_events; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.chat_events (
    install_id uuid NOT NULL,
    event_id text NOT NULL,
    envelope jsonb NOT NULL,
    state text DEFAULT 'queued'::text NOT NULL,
    attempts bigint DEFAULT 0 NOT NULL,
    next_attempt_at timestamp with time zone DEFAULT now() NOT NULL,
    failure_code text,
    received_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT chat_events_attempts_check CHECK ((attempts >= 0)),
    CONSTRAINT chat_events_event_id_check CHECK (((char_length(event_id) >= 1) AND (char_length(event_id) <= 512))),
    CONSTRAINT chat_events_failure_code_check CHECK ((char_length(failure_code) <= 512)),
    CONSTRAINT chat_events_state_check CHECK ((state = ANY (ARRAY['queued'::text, 'processing'::text, 'done'::text, 'failed'::text, 'ignored'::text])))
);
ALTER TABLE ONLY public.chat_events ALTER COLUMN install_id SET (pg_attver=52553480);
ALTER TABLE ONLY public.chat_events ALTER COLUMN event_id SET (pg_attver=52553480);
ALTER TABLE ONLY public.chat_events ALTER COLUMN envelope SET (pg_attver=52553480);
ALTER TABLE ONLY public.chat_events ALTER COLUMN state SET (pg_attver=52553480);
ALTER TABLE ONLY public.chat_events ALTER COLUMN attempts SET (pg_attver=52553480);
ALTER TABLE ONLY public.chat_events ALTER COLUMN next_attempt_at SET (pg_attver=52553480);
ALTER TABLE ONLY public.chat_events ALTER COLUMN failure_code SET (pg_attver=52553480);
ALTER TABLE ONLY public.chat_events ALTER COLUMN received_at SET (pg_attver=52553480);
ALTER TABLE ONLY public.chat_events ALTER COLUMN updated_at SET (pg_attver=52553480);

--
-- Name: chat_installs; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.chat_installs (
    id uuid NOT NULL,
    org_id uuid NOT NULL,
    provider text NOT NULL,
    workspace_id text NOT NULL,
    workspace_name text,
    app_id text,
    app_user_id text NOT NULL,
    app_version bigint,
    client_id text,
    client_reference text,
    verification_reference text,
    token_reference text NOT NULL,
    project_id uuid,
    verified_at timestamp with time zone,
    revoked_at timestamp with time zone,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    dm_prompts_enabled boolean DEFAULT false NOT NULL,
    thread_list_channel text,
    thread_list_connection uuid,
    origin_feedback boolean DEFAULT true NOT NULL,
    alignment_channel text,
    CONSTRAINT chat_installs_alignment_channel_check CHECK (((alignment_channel IS NULL) OR ((char_length(alignment_channel) >= 1) AND (char_length(alignment_channel) <= 256)))),
    CONSTRAINT chat_installs_app_id_check CHECK (((char_length(app_id) >= 1) AND (char_length(app_id) <= 256))),
    CONSTRAINT chat_installs_app_user_id_check CHECK (((char_length(app_user_id) >= 1) AND (char_length(app_user_id) <= 256))),
    CONSTRAINT chat_installs_app_version_check CHECK ((app_version >= 1)),
    CONSTRAINT chat_installs_client_id_check CHECK (((char_length(client_id) >= 1) AND (char_length(client_id) <= 256))),
    CONSTRAINT chat_installs_client_reference_check CHECK (((char_length(client_reference) >= 1) AND (char_length(client_reference) <= 256))),
    CONSTRAINT chat_installs_provider_check CHECK ((provider = 'slack'::text)),
    CONSTRAINT chat_installs_thread_list_channel_check CHECK (((thread_list_channel IS NULL) OR ((char_length(thread_list_channel) >= 1) AND (char_length(thread_list_channel) <= 256)))),
    CONSTRAINT chat_installs_token_reference_check CHECK (((char_length(token_reference) >= 1) AND (char_length(token_reference) <= 256))),
    CONSTRAINT chat_installs_verification_reference_check CHECK (((char_length(verification_reference) >= 1) AND (char_length(verification_reference) <= 256))),
    CONSTRAINT chat_installs_workspace_id_check CHECK (((char_length(workspace_id) >= 1) AND (char_length(workspace_id) <= 256))),
    CONSTRAINT chat_installs_workspace_name_check CHECK ((char_length(workspace_name) <= 256))
);
ALTER TABLE ONLY public.chat_installs ALTER COLUMN id SET (pg_attver=52502560);
ALTER TABLE ONLY public.chat_installs ALTER COLUMN org_id SET (pg_attver=52502560);
ALTER TABLE ONLY public.chat_installs ALTER COLUMN provider SET (pg_attver=52502560);
ALTER TABLE ONLY public.chat_installs ALTER COLUMN workspace_id SET (pg_attver=52502560);
ALTER TABLE ONLY public.chat_installs ALTER COLUMN workspace_name SET (pg_attver=52502560);
ALTER TABLE ONLY public.chat_installs ALTER COLUMN app_id SET (pg_attver=52502560);
ALTER TABLE ONLY public.chat_installs ALTER COLUMN app_user_id SET (pg_attver=52502560);
ALTER TABLE ONLY public.chat_installs ALTER COLUMN app_version SET (pg_attver=52502560);
ALTER TABLE ONLY public.chat_installs ALTER COLUMN client_id SET (pg_attver=52502560);
ALTER TABLE ONLY public.chat_installs ALTER COLUMN client_reference SET (pg_attver=52502560);
ALTER TABLE ONLY public.chat_installs ALTER COLUMN verification_reference SET (pg_attver=52502560);
ALTER TABLE ONLY public.chat_installs ALTER COLUMN token_reference SET (pg_attver=52502560);
ALTER TABLE ONLY public.chat_installs ALTER COLUMN project_id SET (pg_attver=52502560);
ALTER TABLE ONLY public.chat_installs ALTER COLUMN verified_at SET (pg_attver=52502560);
ALTER TABLE ONLY public.chat_installs ALTER COLUMN revoked_at SET (pg_attver=52502560);
ALTER TABLE ONLY public.chat_installs ALTER COLUMN created_at SET (pg_attver=52502560);
ALTER TABLE ONLY public.chat_installs ALTER COLUMN updated_at SET (pg_attver=52502560);
ALTER TABLE ONLY public.chat_installs ALTER COLUMN dm_prompts_enabled SET (pg_attver=53596824);
ALTER TABLE ONLY public.chat_installs ALTER COLUMN thread_list_channel SET (pg_attver=54296312);
ALTER TABLE ONLY public.chat_installs ALTER COLUMN thread_list_connection SET (pg_attver=54352272);
ALTER TABLE ONLY public.chat_installs ALTER COLUMN origin_feedback SET (pg_attver=54848640);
ALTER TABLE ONLY public.chat_installs ALTER COLUMN alignment_channel SET (pg_attver=55455576);

--
-- Name: chat_intros; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.chat_intros (
    install_id uuid NOT NULL,
    external_user_id text NOT NULL,
    introduced_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT chat_intros_external_user_id_check CHECK (((char_length(external_user_id) >= 1) AND (char_length(external_user_id) <= 512)))
);
ALTER TABLE ONLY public.chat_intros ALTER COLUMN install_id SET (pg_attver=53757888);
ALTER TABLE ONLY public.chat_intros ALTER COLUMN external_user_id SET (pg_attver=53757888);
ALTER TABLE ONLY public.chat_intros ALTER COLUMN introduced_at SET (pg_attver=53757888);

--
-- Name: chat_link_offers; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.chat_link_offers (
    token_hash text NOT NULL,
    install_id uuid NOT NULL,
    external_user_id text NOT NULL,
    expires_at timestamp with time zone NOT NULL,
    used_at timestamp with time zone,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    event_id text,
    CONSTRAINT chat_link_offers_event_id_check CHECK (((char_length(event_id) >= 1) AND (char_length(event_id) <= 512))),
    CONSTRAINT chat_link_offers_external_user_id_check CHECK (((char_length(external_user_id) >= 1) AND (char_length(external_user_id) <= 512))),
    CONSTRAINT chat_link_offers_token_hash_check CHECK ((char_length(token_hash) = 64))
);
ALTER TABLE ONLY public.chat_link_offers ALTER COLUMN token_hash SET (pg_attver=52621472);
ALTER TABLE ONLY public.chat_link_offers ALTER COLUMN install_id SET (pg_attver=52621472);
ALTER TABLE ONLY public.chat_link_offers ALTER COLUMN external_user_id SET (pg_attver=52621472);
ALTER TABLE ONLY public.chat_link_offers ALTER COLUMN expires_at SET (pg_attver=52621472);
ALTER TABLE ONLY public.chat_link_offers ALTER COLUMN used_at SET (pg_attver=52621472);
ALTER TABLE ONLY public.chat_link_offers ALTER COLUMN created_at SET (pg_attver=52621472);
ALTER TABLE ONLY public.chat_link_offers ALTER COLUMN event_id SET (pg_attver=53753408);

--
-- Name: chat_links; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.chat_links (
    id uuid NOT NULL,
    install_id uuid NOT NULL,
    external_user_id text NOT NULL,
    actor_id uuid NOT NULL,
    connection_id uuid NOT NULL,
    revoked_at timestamp with time zone,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    dm_prompts boolean DEFAULT true NOT NULL,
    CONSTRAINT chat_links_external_user_id_check CHECK (((char_length(external_user_id) >= 1) AND (char_length(external_user_id) <= 512)))
);
ALTER TABLE ONLY public.chat_links ALTER COLUMN id SET (pg_attver=52589376);
ALTER TABLE ONLY public.chat_links ALTER COLUMN install_id SET (pg_attver=52589376);
ALTER TABLE ONLY public.chat_links ALTER COLUMN external_user_id SET (pg_attver=52589376);
ALTER TABLE ONLY public.chat_links ALTER COLUMN actor_id SET (pg_attver=52589376);
ALTER TABLE ONLY public.chat_links ALTER COLUMN connection_id SET (pg_attver=52589376);
ALTER TABLE ONLY public.chat_links ALTER COLUMN revoked_at SET (pg_attver=52589376);
ALTER TABLE ONLY public.chat_links ALTER COLUMN created_at SET (pg_attver=52589376);
ALTER TABLE ONLY public.chat_links ALTER COLUMN dm_prompts SET (pg_attver=53595448);

--
-- Name: chat_mute_notes; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.chat_mute_notes (
    install_id uuid NOT NULL,
    conversation_id text NOT NULL,
    thread_id text DEFAULT ''::text NOT NULL,
    external_user_id text NOT NULL,
    noted_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT chat_mute_notes_conversation_id_check CHECK (((char_length(conversation_id) >= 1) AND (char_length(conversation_id) <= 512))),
    CONSTRAINT chat_mute_notes_external_user_id_check CHECK (((char_length(external_user_id) >= 1) AND (char_length(external_user_id) <= 512))),
    CONSTRAINT chat_mute_notes_thread_id_check CHECK ((char_length(thread_id) <= 512))
);
ALTER TABLE ONLY public.chat_mute_notes ALTER COLUMN install_id SET (pg_attver=53513800);
ALTER TABLE ONLY public.chat_mute_notes ALTER COLUMN conversation_id SET (pg_attver=53513800);
ALTER TABLE ONLY public.chat_mute_notes ALTER COLUMN thread_id SET (pg_attver=53513800);
ALTER TABLE ONLY public.chat_mute_notes ALTER COLUMN external_user_id SET (pg_attver=53513800);
ALTER TABLE ONLY public.chat_mute_notes ALTER COLUMN noted_at SET (pg_attver=53513800);

--
-- Name: chat_mutes; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.chat_mutes (
    install_id uuid NOT NULL,
    conversation_id text NOT NULL,
    thread_id text DEFAULT ''::text NOT NULL,
    expires_at timestamp with time zone,
    muted_by text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT chat_mutes_conversation_id_check CHECK (((char_length(conversation_id) >= 1) AND (char_length(conversation_id) <= 512))),
    CONSTRAINT chat_mutes_muted_by_check CHECK (((char_length(muted_by) >= 1) AND (char_length(muted_by) <= 512))),
    CONSTRAINT chat_mutes_thread_id_check CHECK ((char_length(thread_id) <= 512))
);
ALTER TABLE ONLY public.chat_mutes ALTER COLUMN install_id SET (pg_attver=53324976);
ALTER TABLE ONLY public.chat_mutes ALTER COLUMN conversation_id SET (pg_attver=53324976);
ALTER TABLE ONLY public.chat_mutes ALTER COLUMN thread_id SET (pg_attver=53324976);
ALTER TABLE ONLY public.chat_mutes ALTER COLUMN expires_at SET (pg_attver=53324976);
ALTER TABLE ONLY public.chat_mutes ALTER COLUMN muted_by SET (pg_attver=53324976);
ALTER TABLE ONLY public.chat_mutes ALTER COLUMN created_at SET (pg_attver=53324976);

--
-- Name: chat_project_clarifications; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.chat_project_clarifications (
    install_id uuid NOT NULL,
    conversation_id text NOT NULL,
    thread_id text NOT NULL,
    external_user_id text NOT NULL,
    original_text text NOT NULL,
    candidate_project_ids uuid[] NOT NULL,
    expires_at timestamp with time zone NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT chat_project_clarifications_conversation_id_check CHECK (((char_length(conversation_id) >= 1) AND (char_length(conversation_id) <= 512))),
    CONSTRAINT chat_project_clarifications_external_user_id_check CHECK (((char_length(external_user_id) >= 1) AND (char_length(external_user_id) <= 512))),
    CONSTRAINT chat_project_clarifications_original_text_check CHECK ((char_length(original_text) <= 8000)),
    CONSTRAINT chat_project_clarifications_thread_id_check CHECK (((char_length(thread_id) >= 1) AND (char_length(thread_id) <= 512)))
);
ALTER TABLE ONLY public.chat_project_clarifications ALTER COLUMN install_id SET (pg_attver=54695080);
ALTER TABLE ONLY public.chat_project_clarifications ALTER COLUMN conversation_id SET (pg_attver=54695080);
ALTER TABLE ONLY public.chat_project_clarifications ALTER COLUMN thread_id SET (pg_attver=54695080);
ALTER TABLE ONLY public.chat_project_clarifications ALTER COLUMN external_user_id SET (pg_attver=54695080);
ALTER TABLE ONLY public.chat_project_clarifications ALTER COLUMN original_text SET (pg_attver=54695080);
ALTER TABLE ONLY public.chat_project_clarifications ALTER COLUMN candidate_project_ids SET (pg_attver=54695080);
ALTER TABLE ONLY public.chat_project_clarifications ALTER COLUMN expires_at SET (pg_attver=54695080);
ALTER TABLE ONLY public.chat_project_clarifications ALTER COLUMN created_at SET (pg_attver=54695080);

--
-- Name: chat_prompts; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.chat_prompts (
    id uuid NOT NULL,
    install_id uuid NOT NULL,
    external_user_id text NOT NULL,
    conversation_id text,
    message_ts text,
    kind text NOT NULL,
    target_id uuid NOT NULL,
    request_id text DEFAULT ''::text NOT NULL,
    detail jsonb DEFAULT '{}'::jsonb NOT NULL,
    attempts integer DEFAULT 0 NOT NULL,
    state text DEFAULT 'open'::text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT chat_prompts_conversation_id_check CHECK ((char_length(conversation_id) <= 512)),
    CONSTRAINT chat_prompts_detail_check CHECK ((jsonb_typeof(detail) = 'object'::text)),
    CONSTRAINT chat_prompts_external_user_id_check CHECK (((char_length(external_user_id) >= 1) AND (char_length(external_user_id) <= 512))),
    CONSTRAINT chat_prompts_message_ts_check CHECK ((char_length(message_ts) <= 64)),
    CONSTRAINT chat_prompts_request_id_check CHECK ((char_length(request_id) <= 512)),
    CONSTRAINT chat_prompts_state_check CHECK ((state = ANY (ARRAY['open'::text, 'answered'::text, 'closed'::text])))
);
ALTER TABLE ONLY public.chat_prompts ALTER COLUMN id SET (pg_attver=53545312);
ALTER TABLE ONLY public.chat_prompts ALTER COLUMN install_id SET (pg_attver=53545312);
ALTER TABLE ONLY public.chat_prompts ALTER COLUMN external_user_id SET (pg_attver=53545312);
ALTER TABLE ONLY public.chat_prompts ALTER COLUMN conversation_id SET (pg_attver=53545312);
ALTER TABLE ONLY public.chat_prompts ALTER COLUMN message_ts SET (pg_attver=53545312);
ALTER TABLE ONLY public.chat_prompts ALTER COLUMN kind SET (pg_attver=53545312);
ALTER TABLE ONLY public.chat_prompts ALTER COLUMN target_id SET (pg_attver=53545312);
ALTER TABLE ONLY public.chat_prompts ALTER COLUMN request_id SET (pg_attver=53545312);
ALTER TABLE ONLY public.chat_prompts ALTER COLUMN detail SET (pg_attver=53545312);
ALTER TABLE ONLY public.chat_prompts ALTER COLUMN attempts SET (pg_attver=53545312);
ALTER TABLE ONLY public.chat_prompts ALTER COLUMN state SET (pg_attver=53545312);
ALTER TABLE ONLY public.chat_prompts ALTER COLUMN created_at SET (pg_attver=53545312);
ALTER TABLE ONLY public.chat_prompts ALTER COLUMN updated_at SET (pg_attver=53545312);

--
-- Name: chat_quiet; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.chat_quiet (
    install_id uuid NOT NULL,
    external_user_id text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT chat_quiet_external_user_id_check CHECK (((char_length(external_user_id) >= 1) AND (char_length(external_user_id) <= 512)))
);
ALTER TABLE ONLY public.chat_quiet ALTER COLUMN install_id SET (pg_attver=53493328);
ALTER TABLE ONLY public.chat_quiet ALTER COLUMN external_user_id SET (pg_attver=53493328);
ALTER TABLE ONLY public.chat_quiet ALTER COLUMN created_at SET (pg_attver=53493328);

--
-- Name: chat_setups; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.chat_setups (
    install_id uuid NOT NULL,
    org_id uuid NOT NULL,
    provider text NOT NULL,
    app_id text NOT NULL,
    client_id text NOT NULL,
    client_reference text NOT NULL,
    verification_reference text,
    app_version bigint NOT NULL,
    state_hash text NOT NULL,
    project_id uuid,
    verified_at timestamp with time zone,
    failure text,
    expires_at timestamp with time zone NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT chat_setups_app_id_check CHECK (((char_length(app_id) >= 1) AND (char_length(app_id) <= 256))),
    CONSTRAINT chat_setups_app_version_check CHECK ((app_version >= 1)),
    CONSTRAINT chat_setups_client_id_check CHECK (((char_length(client_id) >= 1) AND (char_length(client_id) <= 256))),
    CONSTRAINT chat_setups_client_reference_check CHECK (((char_length(client_reference) >= 1) AND (char_length(client_reference) <= 256))),
    CONSTRAINT chat_setups_failure_check CHECK ((char_length(failure) <= 512)),
    CONSTRAINT chat_setups_provider_check CHECK ((provider = 'slack'::text)),
    CONSTRAINT chat_setups_state_hash_check CHECK ((char_length(state_hash) = 64)),
    CONSTRAINT chat_setups_verification_reference_check CHECK (((char_length(verification_reference) >= 1) AND (char_length(verification_reference) <= 256)))
);
ALTER TABLE ONLY public.chat_setups ALTER COLUMN install_id SET (pg_attver=52690728);
ALTER TABLE ONLY public.chat_setups ALTER COLUMN org_id SET (pg_attver=52690728);
ALTER TABLE ONLY public.chat_setups ALTER COLUMN provider SET (pg_attver=52690728);
ALTER TABLE ONLY public.chat_setups ALTER COLUMN app_id SET (pg_attver=52690728);
ALTER TABLE ONLY public.chat_setups ALTER COLUMN client_id SET (pg_attver=52690728);
ALTER TABLE ONLY public.chat_setups ALTER COLUMN client_reference SET (pg_attver=52690728);
ALTER TABLE ONLY public.chat_setups ALTER COLUMN verification_reference SET (pg_attver=52690728);
ALTER TABLE ONLY public.chat_setups ALTER COLUMN app_version SET (pg_attver=52690728);
ALTER TABLE ONLY public.chat_setups ALTER COLUMN state_hash SET (pg_attver=52690728);
ALTER TABLE ONLY public.chat_setups ALTER COLUMN project_id SET (pg_attver=52690728);
ALTER TABLE ONLY public.chat_setups ALTER COLUMN verified_at SET (pg_attver=52690728);
ALTER TABLE ONLY public.chat_setups ALTER COLUMN failure SET (pg_attver=52690728);
ALTER TABLE ONLY public.chat_setups ALTER COLUMN expires_at SET (pg_attver=52690728);
ALTER TABLE ONLY public.chat_setups ALTER COLUMN created_at SET (pg_attver=52690728);

--
-- Name: chat_thread_offers; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.chat_thread_offers (
    id uuid NOT NULL,
    install_id uuid NOT NULL,
    org_id uuid NOT NULL,
    project_id uuid NOT NULL,
    decision_id uuid NOT NULL,
    conversation_id text NOT NULL,
    thread_id text NOT NULL,
    message_ts text,
    title text NOT NULL,
    brief text NOT NULL,
    speakers jsonb DEFAULT '[]'::jsonb NOT NULL,
    suggestions jsonb DEFAULT '[]'::jsonb NOT NULL,
    state text DEFAULT 'open'::text NOT NULL,
    hamster_thread_id uuid,
    acted_by uuid,
    acted_event_id text,
    looped_in jsonb DEFAULT '[]'::jsonb NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT chat_thread_offers_acted_event_id_check CHECK ((char_length(acted_event_id) <= 128)),
    CONSTRAINT chat_thread_offers_brief_check CHECK (((char_length(brief) >= 1) AND (char_length(brief) <= 4000))),
    CONSTRAINT chat_thread_offers_conversation_id_check CHECK (((char_length(conversation_id) >= 1) AND (char_length(conversation_id) <= 512))),
    CONSTRAINT chat_thread_offers_message_ts_check CHECK (((char_length(message_ts) >= 1) AND (char_length(message_ts) <= 128))),
    CONSTRAINT chat_thread_offers_state_check CHECK ((state = ANY (ARRAY['open'::text, 'started'::text, 'dismissed'::text]))),
    CONSTRAINT chat_thread_offers_thread_id_check CHECK (((char_length(thread_id) >= 1) AND (char_length(thread_id) <= 512))),
    CONSTRAINT chat_thread_offers_title_check CHECK (((char_length(title) >= 1) AND (char_length(title) <= 240)))
);
ALTER TABLE ONLY public.chat_thread_offers ALTER COLUMN id SET (pg_attver=54744496);
ALTER TABLE ONLY public.chat_thread_offers ALTER COLUMN install_id SET (pg_attver=54744496);
ALTER TABLE ONLY public.chat_thread_offers ALTER COLUMN org_id SET (pg_attver=54744496);
ALTER TABLE ONLY public.chat_thread_offers ALTER COLUMN project_id SET (pg_attver=54744496);
ALTER TABLE ONLY public.chat_thread_offers ALTER COLUMN decision_id SET (pg_attver=54744496);
ALTER TABLE ONLY public.chat_thread_offers ALTER COLUMN conversation_id SET (pg_attver=54744496);
ALTER TABLE ONLY public.chat_thread_offers ALTER COLUMN thread_id SET (pg_attver=54744496);
ALTER TABLE ONLY public.chat_thread_offers ALTER COLUMN message_ts SET (pg_attver=54744496);
ALTER TABLE ONLY public.chat_thread_offers ALTER COLUMN title SET (pg_attver=54744496);
ALTER TABLE ONLY public.chat_thread_offers ALTER COLUMN brief SET (pg_attver=54744496);
ALTER TABLE ONLY public.chat_thread_offers ALTER COLUMN speakers SET (pg_attver=54744496);
ALTER TABLE ONLY public.chat_thread_offers ALTER COLUMN suggestions SET (pg_attver=54744496);
ALTER TABLE ONLY public.chat_thread_offers ALTER COLUMN state SET (pg_attver=54744496);
ALTER TABLE ONLY public.chat_thread_offers ALTER COLUMN hamster_thread_id SET (pg_attver=54744496);
ALTER TABLE ONLY public.chat_thread_offers ALTER COLUMN acted_by SET (pg_attver=54744496);
ALTER TABLE ONLY public.chat_thread_offers ALTER COLUMN acted_event_id SET (pg_attver=54744496);
ALTER TABLE ONLY public.chat_thread_offers ALTER COLUMN looped_in SET (pg_attver=54744496);
ALTER TABLE ONLY public.chat_thread_offers ALTER COLUMN created_at SET (pg_attver=54744496);
ALTER TABLE ONLY public.chat_thread_offers ALTER COLUMN updated_at SET (pg_attver=54744496);

--
-- Name: chat_unfurl_targets; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.chat_unfurl_targets (
    unfurl_id uuid NOT NULL,
    kind text NOT NULL,
    entity_id uuid NOT NULL
);
ALTER TABLE ONLY public.chat_unfurl_targets ALTER COLUMN unfurl_id SET (pg_attver=54890992);
ALTER TABLE ONLY public.chat_unfurl_targets ALTER COLUMN kind SET (pg_attver=54890992);
ALTER TABLE ONLY public.chat_unfurl_targets ALTER COLUMN entity_id SET (pg_attver=54890992);

--
-- Name: chat_unfurls; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.chat_unfurls (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    install_id uuid NOT NULL,
    org_id uuid NOT NULL,
    channel_id text NOT NULL,
    message_ts text NOT NULL,
    sharer_actor_id uuid NOT NULL,
    channel_kind text NOT NULL,
    links jsonb NOT NULL,
    card_hash text NOT NULL,
    dirty_at timestamp with time zone,
    expires_at timestamp with time zone DEFAULT (now() + '7 days'::interval) NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY public.chat_unfurls ALTER COLUMN id SET (pg_attver=54851856);
ALTER TABLE ONLY public.chat_unfurls ALTER COLUMN install_id SET (pg_attver=54851856);
ALTER TABLE ONLY public.chat_unfurls ALTER COLUMN org_id SET (pg_attver=54851856);
ALTER TABLE ONLY public.chat_unfurls ALTER COLUMN channel_id SET (pg_attver=54851856);
ALTER TABLE ONLY public.chat_unfurls ALTER COLUMN message_ts SET (pg_attver=54851856);
ALTER TABLE ONLY public.chat_unfurls ALTER COLUMN sharer_actor_id SET (pg_attver=54851856);
ALTER TABLE ONLY public.chat_unfurls ALTER COLUMN channel_kind SET (pg_attver=54851856);
ALTER TABLE ONLY public.chat_unfurls ALTER COLUMN links SET (pg_attver=54851856);
ALTER TABLE ONLY public.chat_unfurls ALTER COLUMN card_hash SET (pg_attver=54851856);
ALTER TABLE ONLY public.chat_unfurls ALTER COLUMN dirty_at SET (pg_attver=54851856);
ALTER TABLE ONLY public.chat_unfurls ALTER COLUMN expires_at SET (pg_attver=54851856);
ALTER TABLE ONLY public.chat_unfurls ALTER COLUMN created_at SET (pg_attver=54851856);
ALTER TABLE ONLY public.chat_unfurls ALTER COLUMN updated_at SET (pg_attver=54851856);

--
-- Name: commands; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.commands (
    org_id uuid NOT NULL,
    actor_id uuid NOT NULL,
    operation_id text NOT NULL,
    kind text NOT NULL,
    payload_hash text NOT NULL,
    request jsonb NOT NULL,
    result jsonb,
    state text DEFAULT 'pending'::text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY public.commands ALTER COLUMN org_id SET (pg_attver=45738976);
ALTER TABLE ONLY public.commands ALTER COLUMN actor_id SET (pg_attver=45738976);
ALTER TABLE ONLY public.commands ALTER COLUMN operation_id SET (pg_attver=45738976);
ALTER TABLE ONLY public.commands ALTER COLUMN kind SET (pg_attver=45738976);
ALTER TABLE ONLY public.commands ALTER COLUMN payload_hash SET (pg_attver=45738976);
ALTER TABLE ONLY public.commands ALTER COLUMN request SET (pg_attver=45738976);
ALTER TABLE ONLY public.commands ALTER COLUMN result SET (pg_attver=45738976);
ALTER TABLE ONLY public.commands ALTER COLUMN state SET (pg_attver=45738976);
ALTER TABLE ONLY public.commands ALTER COLUMN created_at SET (pg_attver=45738976);

--
-- Name: conversation_ask_cancellations; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.conversation_ask_cancellations (
    conversation_id uuid NOT NULL,
    ask_operation text NOT NULL,
    cancelled_by uuid NOT NULL,
    operation_id text,
    stop text NOT NULL,
    cancelled_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT conversation_ask_cancellations_ask_operation_check CHECK (((char_length(ask_operation) >= 1) AND (char_length(ask_operation) <= 512))),
    CONSTRAINT conversation_ask_cancellations_operation_id_check CHECK (((operation_id IS NULL) OR ((char_length(operation_id) >= 1) AND (char_length(operation_id) <= 128)))),
    CONSTRAINT conversation_ask_cancellations_stop_check CHECK ((stop = ANY (ARRAY['sent'::text, 'withdrawn'::text])))
);
ALTER TABLE ONLY public.conversation_ask_cancellations ALTER COLUMN conversation_id SET (pg_attver=55099424);
ALTER TABLE ONLY public.conversation_ask_cancellations ALTER COLUMN ask_operation SET (pg_attver=55099424);
ALTER TABLE ONLY public.conversation_ask_cancellations ALTER COLUMN cancelled_by SET (pg_attver=55099424);
ALTER TABLE ONLY public.conversation_ask_cancellations ALTER COLUMN operation_id SET (pg_attver=55099424);
ALTER TABLE ONLY public.conversation_ask_cancellations ALTER COLUMN stop SET (pg_attver=55099424);
ALTER TABLE ONLY public.conversation_ask_cancellations ALTER COLUMN cancelled_at SET (pg_attver=55099424);

--
-- Name: conversation_events; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.conversation_events (
    conversation_id uuid NOT NULL,
    generation bigint NOT NULL,
    harness_index bigint NOT NULL,
    event jsonb NOT NULL,
    recorded_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT conversation_events_harness_index_check CHECK ((harness_index >= 0))
);
ALTER TABLE ONLY public.conversation_events ALTER COLUMN conversation_id SET (pg_attver=49315640);
ALTER TABLE ONLY public.conversation_events ALTER COLUMN generation SET (pg_attver=49315640);
ALTER TABLE ONLY public.conversation_events ALTER COLUMN harness_index SET (pg_attver=49315640);
ALTER TABLE ONLY public.conversation_events ALTER COLUMN event SET (pg_attver=49315640);
ALTER TABLE ONLY public.conversation_events ALTER COLUMN recorded_at SET (pg_attver=49315640);

--
-- Name: conversation_question_dismissals; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.conversation_question_dismissals (
    conversation_id uuid NOT NULL,
    input_request_id text NOT NULL,
    reason text NOT NULL,
    dismissed_by uuid NOT NULL,
    dismissed_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT conversation_question_dismissals_input_request_id_check CHECK (((char_length(input_request_id) >= 1) AND (char_length(input_request_id) <= 512))),
    CONSTRAINT conversation_question_dismissals_reason_check CHECK ((reason = ANY (ARRAY['dismissed'::text, 'replied'::text])))
);
ALTER TABLE ONLY public.conversation_question_dismissals ALTER COLUMN conversation_id SET (pg_attver=53860368);
ALTER TABLE ONLY public.conversation_question_dismissals ALTER COLUMN input_request_id SET (pg_attver=53860368);
ALTER TABLE ONLY public.conversation_question_dismissals ALTER COLUMN reason SET (pg_attver=53860368);
ALTER TABLE ONLY public.conversation_question_dismissals ALTER COLUMN dismissed_by SET (pg_attver=53860368);
ALTER TABLE ONLY public.conversation_question_dismissals ALTER COLUMN dismissed_at SET (pg_attver=53860368);

--
-- Name: conversation_question_endings; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.conversation_question_endings (
    conversation_id uuid NOT NULL,
    input_request_id text NOT NULL,
    reason text NOT NULL,
    ended_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT conversation_question_endings_input_request_id_check CHECK (((char_length(input_request_id) >= 1) AND (char_length(input_request_id) <= 512)))
);
ALTER TABLE ONLY public.conversation_question_endings ALTER COLUMN conversation_id SET (pg_attver=54169320);
ALTER TABLE ONLY public.conversation_question_endings ALTER COLUMN input_request_id SET (pg_attver=54169320);
ALTER TABLE ONLY public.conversation_question_endings ALTER COLUMN reason SET (pg_attver=54169320);
ALTER TABLE ONLY public.conversation_question_endings ALTER COLUMN ended_at SET (pg_attver=54169320);

--
-- Name: conversation_sessions; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.conversation_sessions (
    conversation_id uuid NOT NULL,
    generation bigint NOT NULL,
    harness_session_id text NOT NULL,
    state text DEFAULT 'active'::text NOT NULL,
    ended_reason text,
    synced_index bigint DEFAULT '-1'::integer NOT NULL,
    synced_at timestamp with time zone,
    last_activity_at timestamp with time zone DEFAULT now() NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    ended_at timestamp with time zone,
    route_binding uuid,
    host_context_sha256 text,
    host_context_delivery text,
    CONSTRAINT conversation_sessions_check CHECK (((state = 'ended'::text) = (ended_reason IS NOT NULL))),
    CONSTRAINT conversation_sessions_generation_check CHECK ((generation > 0)),
    CONSTRAINT conversation_sessions_harness_session_id_check CHECK (((length(harness_session_id) >= 1) AND (length(harness_session_id) <= 256))),
    CONSTRAINT conversation_sessions_state_check CHECK ((state = ANY (ARRAY['active'::text, 'ended'::text]))),
    CONSTRAINT conversation_sessions_synced_index_check CHECK ((synced_index >= '-1'::integer))
);
ALTER TABLE ONLY public.conversation_sessions ALTER COLUMN conversation_id SET (pg_attver=49276928);
ALTER TABLE ONLY public.conversation_sessions ALTER COLUMN generation SET (pg_attver=49276928);
ALTER TABLE ONLY public.conversation_sessions ALTER COLUMN harness_session_id SET (pg_attver=49276928);
ALTER TABLE ONLY public.conversation_sessions ALTER COLUMN state SET (pg_attver=49276928);
ALTER TABLE ONLY public.conversation_sessions ALTER COLUMN ended_reason SET (pg_attver=49276928);
ALTER TABLE ONLY public.conversation_sessions ALTER COLUMN synced_index SET (pg_attver=49276928);
ALTER TABLE ONLY public.conversation_sessions ALTER COLUMN synced_at SET (pg_attver=49276928);
ALTER TABLE ONLY public.conversation_sessions ALTER COLUMN last_activity_at SET (pg_attver=49276928);
ALTER TABLE ONLY public.conversation_sessions ALTER COLUMN created_at SET (pg_attver=49276928);
ALTER TABLE ONLY public.conversation_sessions ALTER COLUMN ended_at SET (pg_attver=49276928);
ALTER TABLE ONLY public.conversation_sessions ALTER COLUMN route_binding SET (pg_attver=49339424);
ALTER TABLE ONLY public.conversation_sessions ALTER COLUMN host_context_sha256 SET (pg_attver=50792040);
ALTER TABLE ONLY public.conversation_sessions ALTER COLUMN host_context_delivery SET (pg_attver=50792552);

--
-- Name: delivery_sandbox_offer; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.delivery_sandbox_offer (
    id boolean DEFAULT true NOT NULL,
    sizes text[] NOT NULL,
    reported_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT delivery_sandbox_offer_id_check CHECK (id)
);
ALTER TABLE ONLY public.delivery_sandbox_offer ALTER COLUMN id SET (pg_attver=54244720);
ALTER TABLE ONLY public.delivery_sandbox_offer ALTER COLUMN sizes SET (pg_attver=54244720);
ALTER TABLE ONLY public.delivery_sandbox_offer ALTER COLUMN reported_at SET (pg_attver=54244720);

--
-- Name: dependency_preparation_runtimes; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.dependency_preparation_runtimes (
    singleton boolean DEFAULT true NOT NULL,
    runtimes jsonb NOT NULL,
    studio_started_at timestamp with time zone NOT NULL,
    seen_at timestamp with time zone NOT NULL,
    CONSTRAINT dependency_preparation_runtimes_singleton_check CHECK (singleton)
);
ALTER TABLE ONLY public.dependency_preparation_runtimes ALTER COLUMN singleton SET (pg_attver=52129280);
ALTER TABLE ONLY public.dependency_preparation_runtimes ALTER COLUMN runtimes SET (pg_attver=52129280);
ALTER TABLE ONLY public.dependency_preparation_runtimes ALTER COLUMN studio_started_at SET (pg_attver=52129280);
ALTER TABLE ONLY public.dependency_preparation_runtimes ALTER COLUMN seen_at SET (pg_attver=52129280);

--
-- Name: desktop_authorizations; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.desktop_authorizations (
    state text NOT NULL,
    binding_hash text NOT NULL,
    redirect_uri text NOT NULL,
    code_challenge text NOT NULL,
    expires_at timestamp with time zone NOT NULL,
    code_hash text,
    code_expires_at timestamp with time zone,
    browser_session_id uuid,
    used_at timestamp with time zone
);
ALTER TABLE ONLY public.desktop_authorizations ALTER COLUMN state SET (pg_attver=54368896);
ALTER TABLE ONLY public.desktop_authorizations ALTER COLUMN binding_hash SET (pg_attver=54368896);
ALTER TABLE ONLY public.desktop_authorizations ALTER COLUMN redirect_uri SET (pg_attver=54368896);
ALTER TABLE ONLY public.desktop_authorizations ALTER COLUMN code_challenge SET (pg_attver=54368896);
ALTER TABLE ONLY public.desktop_authorizations ALTER COLUMN expires_at SET (pg_attver=54368896);
ALTER TABLE ONLY public.desktop_authorizations ALTER COLUMN code_hash SET (pg_attver=54368896);
ALTER TABLE ONLY public.desktop_authorizations ALTER COLUMN code_expires_at SET (pg_attver=54368896);
ALTER TABLE ONLY public.desktop_authorizations ALTER COLUMN browser_session_id SET (pg_attver=54368896);
ALTER TABLE ONLY public.desktop_authorizations ALTER COLUMN used_at SET (pg_attver=54368896);

--
-- Name: documents; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.documents (
    document_id uuid NOT NULL,
    snapshot bytea NOT NULL,
    snapshot_sequence bigint DEFAULT 0 NOT NULL,
    sequence bigint DEFAULT 0 NOT NULL,
    initial_document jsonb NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY public.documents ALTER COLUMN document_id SET (pg_attver=46328416);
ALTER TABLE ONLY public.documents ALTER COLUMN snapshot SET (pg_attver=46328416);
ALTER TABLE ONLY public.documents ALTER COLUMN snapshot_sequence SET (pg_attver=46328416);
ALTER TABLE ONLY public.documents ALTER COLUMN sequence SET (pg_attver=46328416);
ALTER TABLE ONLY public.documents ALTER COLUMN initial_document SET (pg_attver=46328416);
ALTER TABLE ONLY public.documents ALTER COLUMN updated_at SET (pg_attver=46328416);

--
-- Name: email_confirmations; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.email_confirmations (
    id uuid NOT NULL,
    org_id uuid NOT NULL,
    connection_id uuid NOT NULL,
    binding_id uuid NOT NULL,
    binding_epoch bigint NOT NULL,
    actor_id uuid NOT NULL,
    resource_id uuid NOT NULL,
    uid_validity bigint NOT NULL,
    uid bigint NOT NULL,
    envelope jsonb NOT NULL,
    digest text NOT NULL,
    state text DEFAULT 'pending'::text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    expires_at timestamp with time zone DEFAULT (now() + '00:15:00'::interval) NOT NULL,
    confirmed_at timestamp with time zone,
    event_id uuid,
    CONSTRAINT email_confirmations_check CHECK (((state = 'confirmed'::text) = (confirmed_at IS NOT NULL))),
    CONSTRAINT email_confirmations_check1 CHECK (((event_id IS NULL) OR (state = 'confirmed'::text))),
    CONSTRAINT email_confirmations_check2 CHECK ((expires_at = (created_at + '00:15:00'::interval))),
    CONSTRAINT email_confirmations_digest_check CHECK ((length(digest) = 64)),
    CONSTRAINT email_confirmations_envelope_check CHECK ((octet_length((envelope)::text) <= 128000)),
    CONSTRAINT email_confirmations_state_check CHECK ((state = ANY (ARRAY['pending'::text, 'confirmed'::text, 'declined'::text]))),
    CONSTRAINT email_confirmations_uid_check CHECK (((uid >= 1) AND (uid <= '4294967295'::bigint))),
    CONSTRAINT email_confirmations_uid_validity_check CHECK (((uid_validity >= 1) AND (uid_validity <= '4294967295'::bigint)))
);
ALTER TABLE ONLY public.email_confirmations ALTER COLUMN id SET (pg_attver=49444016);
ALTER TABLE ONLY public.email_confirmations ALTER COLUMN org_id SET (pg_attver=49444016);
ALTER TABLE ONLY public.email_confirmations ALTER COLUMN connection_id SET (pg_attver=49444016);
ALTER TABLE ONLY public.email_confirmations ALTER COLUMN binding_id SET (pg_attver=49444016);
ALTER TABLE ONLY public.email_confirmations ALTER COLUMN binding_epoch SET (pg_attver=49444016);
ALTER TABLE ONLY public.email_confirmations ALTER COLUMN actor_id SET (pg_attver=49444016);
ALTER TABLE ONLY public.email_confirmations ALTER COLUMN resource_id SET (pg_attver=49444016);
ALTER TABLE ONLY public.email_confirmations ALTER COLUMN uid_validity SET (pg_attver=49444016);
ALTER TABLE ONLY public.email_confirmations ALTER COLUMN uid SET (pg_attver=49444016);
ALTER TABLE ONLY public.email_confirmations ALTER COLUMN envelope SET (pg_attver=49444016);
ALTER TABLE ONLY public.email_confirmations ALTER COLUMN digest SET (pg_attver=49444016);
ALTER TABLE ONLY public.email_confirmations ALTER COLUMN state SET (pg_attver=49444016);
ALTER TABLE ONLY public.email_confirmations ALTER COLUMN created_at SET (pg_attver=49444016);
ALTER TABLE ONLY public.email_confirmations ALTER COLUMN expires_at SET (pg_attver=49444016);
ALTER TABLE ONLY public.email_confirmations ALTER COLUMN confirmed_at SET (pg_attver=49444016);
ALTER TABLE ONLY public.email_confirmations ALTER COLUMN event_id SET (pg_attver=49444016);

--
-- Name: external_decision_challenges; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.external_decision_challenges (
    id uuid NOT NULL,
    org_id uuid NOT NULL,
    project_id uuid NOT NULL,
    requester_actor_id uuid NOT NULL,
    creation_operation_id text NOT NULL,
    thread_id uuid NOT NULL,
    expected_version bigint NOT NULL,
    respondent_id uuid NOT NULL,
    action text NOT NULL,
    payload jsonb NOT NULL,
    request_hash text NOT NULL,
    normalized_request jsonb NOT NULL,
    origin_grant_id uuid NOT NULL,
    auth_revision bigint NOT NULL,
    source_versions jsonb NOT NULL,
    canonical_evidence jsonb NOT NULL,
    expires_in_seconds integer NOT NULL,
    expires_at timestamp with time zone NOT NULL,
    state text DEFAULT 'pending'::text NOT NULL,
    response_operation_id text,
    human_decision text,
    responded_by uuid,
    responded_at timestamp with time zone,
    owning_operation_id text,
    owning_receipt jsonb,
    created_at timestamp with time zone NOT NULL,
    CONSTRAINT external_decision_challenges_action_check CHECK ((action = ANY (ARRAY['review'::text, 'accept'::text, 'release'::text]))),
    CONSTRAINT external_decision_challenges_canonical_evidence_check CHECK ((jsonb_typeof(canonical_evidence) = 'object'::text)),
    CONSTRAINT external_decision_challenges_check CHECK ((expires_at = (created_at + ((expires_in_seconds)::double precision * '00:00:01'::interval)))),
    CONSTRAINT external_decision_challenges_check1 CHECK (((state <> 'pending'::text) OR ((response_operation_id IS NULL) AND (human_decision IS NULL) AND (responded_by IS NULL) AND (responded_at IS NULL) AND (owning_operation_id IS NULL) AND (owning_receipt IS NULL)))),
    CONSTRAINT external_decision_challenges_check2 CHECK (((state <> ALL (ARRAY['declined'::text, 'expired'::text])) OR ((owning_operation_id IS NULL) AND (owning_receipt IS NULL)))),
    CONSTRAINT external_decision_challenges_check3 CHECK ((((response_operation_id IS NULL) AND (human_decision IS NULL) AND (responded_by IS NULL) AND (responded_at IS NULL)) OR ((response_operation_id IS NOT NULL) AND (human_decision IS NOT NULL) AND (responded_by IS NOT NULL) AND (responded_by = respondent_id) AND (responded_at IS NOT NULL)))),
    CONSTRAINT external_decision_challenges_check4 CHECK (((state <> ALL (ARRAY['approved'::text, 'admitted'::text, 'completed'::text])) OR ((human_decision IS NOT NULL) AND (human_decision = 'approve'::text)))),
    CONSTRAINT external_decision_challenges_check5 CHECK (((state <> 'declined'::text) OR ((human_decision IS NOT NULL) AND (human_decision = 'decline'::text)))),
    CONSTRAINT external_decision_challenges_check6 CHECK (((state <> ALL (ARRAY['admitted'::text, 'completed'::text])) OR (owning_operation_id IS NOT NULL))),
    CONSTRAINT external_decision_challenges_check7 CHECK (((state <> 'completed'::text) OR (owning_receipt IS NOT NULL))),
    CONSTRAINT external_decision_challenges_creation_operation_id_check CHECK ((creation_operation_id ~ '^[A-Za-z0-9:_.-]{1,128}$'::text)),
    CONSTRAINT external_decision_challenges_expected_version_check CHECK ((expected_version >= 0)),
    CONSTRAINT external_decision_challenges_expires_in_seconds_check CHECK (((expires_in_seconds >= 60) AND (expires_in_seconds <= 3600))),
    CONSTRAINT external_decision_challenges_human_decision_check CHECK ((human_decision = ANY (ARRAY['approve'::text, 'decline'::text]))),
    CONSTRAINT external_decision_challenges_normalized_request_check CHECK ((jsonb_typeof(normalized_request) = 'object'::text)),
    CONSTRAINT external_decision_challenges_owning_operation_id_check CHECK ((owning_operation_id ~ '^[A-Za-z0-9:_.-]{1,128}$'::text)),
    CONSTRAINT external_decision_challenges_owning_receipt_check CHECK ((jsonb_typeof(owning_receipt) = 'object'::text)),
    CONSTRAINT external_decision_challenges_payload_check CHECK ((jsonb_typeof(payload) = 'object'::text)),
    CONSTRAINT external_decision_challenges_request_hash_check CHECK ((length(request_hash) = 64)),
    CONSTRAINT external_decision_challenges_response_operation_id_check CHECK ((response_operation_id ~ '^[A-Za-z0-9:_.-]{1,128}$'::text)),
    CONSTRAINT external_decision_challenges_source_versions_check CHECK ((jsonb_typeof(source_versions) = 'array'::text)),
    CONSTRAINT external_decision_challenges_state_check CHECK ((state = ANY (ARRAY['pending'::text, 'approved'::text, 'declined'::text, 'admitted'::text, 'completed'::text, 'expired'::text, 'rejected'::text])))
);
ALTER TABLE ONLY public.external_decision_challenges ALTER COLUMN id SET (pg_attver=46445024);
ALTER TABLE ONLY public.external_decision_challenges ALTER COLUMN org_id SET (pg_attver=46445024);
ALTER TABLE ONLY public.external_decision_challenges ALTER COLUMN project_id SET (pg_attver=46445024);
ALTER TABLE ONLY public.external_decision_challenges ALTER COLUMN requester_actor_id SET (pg_attver=46445024);
ALTER TABLE ONLY public.external_decision_challenges ALTER COLUMN creation_operation_id SET (pg_attver=46445024);
ALTER TABLE ONLY public.external_decision_challenges ALTER COLUMN thread_id SET (pg_attver=46445024);
ALTER TABLE ONLY public.external_decision_challenges ALTER COLUMN expected_version SET (pg_attver=46445024);
ALTER TABLE ONLY public.external_decision_challenges ALTER COLUMN respondent_id SET (pg_attver=46445024);
ALTER TABLE ONLY public.external_decision_challenges ALTER COLUMN action SET (pg_attver=46445024);
ALTER TABLE ONLY public.external_decision_challenges ALTER COLUMN payload SET (pg_attver=46445024);
ALTER TABLE ONLY public.external_decision_challenges ALTER COLUMN request_hash SET (pg_attver=46445024);
ALTER TABLE ONLY public.external_decision_challenges ALTER COLUMN normalized_request SET (pg_attver=46445024);
ALTER TABLE ONLY public.external_decision_challenges ALTER COLUMN origin_grant_id SET (pg_attver=46445024);
ALTER TABLE ONLY public.external_decision_challenges ALTER COLUMN auth_revision SET (pg_attver=46445024);
ALTER TABLE ONLY public.external_decision_challenges ALTER COLUMN source_versions SET (pg_attver=46445024);
ALTER TABLE ONLY public.external_decision_challenges ALTER COLUMN canonical_evidence SET (pg_attver=46445024);
ALTER TABLE ONLY public.external_decision_challenges ALTER COLUMN expires_in_seconds SET (pg_attver=46445024);
ALTER TABLE ONLY public.external_decision_challenges ALTER COLUMN expires_at SET (pg_attver=46445024);
ALTER TABLE ONLY public.external_decision_challenges ALTER COLUMN state SET (pg_attver=46445024);
ALTER TABLE ONLY public.external_decision_challenges ALTER COLUMN response_operation_id SET (pg_attver=46445024);
ALTER TABLE ONLY public.external_decision_challenges ALTER COLUMN human_decision SET (pg_attver=46445024);
ALTER TABLE ONLY public.external_decision_challenges ALTER COLUMN responded_by SET (pg_attver=46445024);
ALTER TABLE ONLY public.external_decision_challenges ALTER COLUMN responded_at SET (pg_attver=46445024);
ALTER TABLE ONLY public.external_decision_challenges ALTER COLUMN owning_operation_id SET (pg_attver=46445024);
ALTER TABLE ONLY public.external_decision_challenges ALTER COLUMN owning_receipt SET (pg_attver=46445024);
ALTER TABLE ONLY public.external_decision_challenges ALTER COLUMN created_at SET (pg_attver=46445024);

--
-- Name: external_identities; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.external_identities (
    id uuid NOT NULL,
    user_id uuid NOT NULL,
    issuer text NOT NULL,
    subject text NOT NULL,
    recovery boolean DEFAULT false NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY public.external_identities ALTER COLUMN id SET (pg_attver=49518224);
ALTER TABLE ONLY public.external_identities ALTER COLUMN user_id SET (pg_attver=49518224);
ALTER TABLE ONLY public.external_identities ALTER COLUMN issuer SET (pg_attver=49518224);
ALTER TABLE ONLY public.external_identities ALTER COLUMN subject SET (pg_attver=49518224);
ALTER TABLE ONLY public.external_identities ALTER COLUMN recovery SET (pg_attver=49518224);
ALTER TABLE ONLY public.external_identities ALTER COLUMN created_at SET (pg_attver=49518224);

--
-- Name: federation_grants; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.federation_grants (
    identity_id uuid NOT NULL,
    org_id uuid NOT NULL,
    active boolean DEFAULT true NOT NULL
);
ALTER TABLE ONLY public.federation_grants ALTER COLUMN identity_id SET (pg_attver=46007264);
ALTER TABLE ONLY public.federation_grants ALTER COLUMN org_id SET (pg_attver=46007264);
ALTER TABLE ONLY public.federation_grants ALTER COLUMN active SET (pg_attver=46007264);

--
-- Name: federation_handoffs; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.federation_handoffs (
    id uuid NOT NULL,
    tenant_id text NOT NULL,
    binding_hash text NOT NULL,
    code_hash text,
    session_id uuid,
    user_id uuid,
    expires_at timestamp with time zone DEFAULT (now() + '00:05:00'::interval) NOT NULL,
    code_expires_at timestamp with time zone
);
ALTER TABLE ONLY public.federation_handoffs ALTER COLUMN id SET (pg_attver=46056984);
ALTER TABLE ONLY public.federation_handoffs ALTER COLUMN tenant_id SET (pg_attver=46056984);
ALTER TABLE ONLY public.federation_handoffs ALTER COLUMN binding_hash SET (pg_attver=46056984);
ALTER TABLE ONLY public.federation_handoffs ALTER COLUMN code_hash SET (pg_attver=46056984);
ALTER TABLE ONLY public.federation_handoffs ALTER COLUMN session_id SET (pg_attver=46056984);
ALTER TABLE ONLY public.federation_handoffs ALTER COLUMN user_id SET (pg_attver=46056984);
ALTER TABLE ONLY public.federation_handoffs ALTER COLUMN expires_at SET (pg_attver=46056984);
ALTER TABLE ONLY public.federation_handoffs ALTER COLUMN code_expires_at SET (pg_attver=46056984);

--
-- Name: federation_identities; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.federation_identities (
    id uuid NOT NULL,
    provider text NOT NULL,
    issuer text NOT NULL,
    subject text NOT NULL,
    user_id uuid NOT NULL,
    active boolean DEFAULT true NOT NULL
);
ALTER TABLE ONLY public.federation_identities ALTER COLUMN id SET (pg_attver=45968576);
ALTER TABLE ONLY public.federation_identities ALTER COLUMN provider SET (pg_attver=45968576);
ALTER TABLE ONLY public.federation_identities ALTER COLUMN issuer SET (pg_attver=45968576);
ALTER TABLE ONLY public.federation_identities ALTER COLUMN subject SET (pg_attver=45968576);
ALTER TABLE ONLY public.federation_identities ALTER COLUMN user_id SET (pg_attver=45968576);
ALTER TABLE ONLY public.federation_identities ALTER COLUMN active SET (pg_attver=45968576);

--
-- Name: federation_invitations; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.federation_invitations (
    provider text NOT NULL,
    issuer text NOT NULL,
    subject text NOT NULL,
    org_id uuid NOT NULL,
    administrator boolean DEFAULT false NOT NULL,
    accepted_by uuid,
    revoked_at timestamp with time zone
);
ALTER TABLE ONLY public.federation_invitations ALTER COLUMN provider SET (pg_attver=45986544);
ALTER TABLE ONLY public.federation_invitations ALTER COLUMN issuer SET (pg_attver=45986544);
ALTER TABLE ONLY public.federation_invitations ALTER COLUMN subject SET (pg_attver=45986544);
ALTER TABLE ONLY public.federation_invitations ALTER COLUMN org_id SET (pg_attver=45986544);
ALTER TABLE ONLY public.federation_invitations ALTER COLUMN administrator SET (pg_attver=45986544);
ALTER TABLE ONLY public.federation_invitations ALTER COLUMN accepted_by SET (pg_attver=45986544);
ALTER TABLE ONLY public.federation_invitations ALTER COLUMN revoked_at SET (pg_attver=45986544);

--
-- Name: federation_logins; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.federation_logins (
    state_hash text NOT NULL,
    binding_hash text NOT NULL,
    provider text NOT NULL,
    issuer text NOT NULL,
    nonce text NOT NULL,
    verifier text NOT NULL,
    continuation uuid,
    expires_at timestamp with time zone DEFAULT (now() + '00:10:00'::interval) NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY public.federation_logins ALTER COLUMN state_hash SET (pg_attver=46015608);
ALTER TABLE ONLY public.federation_logins ALTER COLUMN binding_hash SET (pg_attver=46015608);
ALTER TABLE ONLY public.federation_logins ALTER COLUMN provider SET (pg_attver=46015608);
ALTER TABLE ONLY public.federation_logins ALTER COLUMN issuer SET (pg_attver=46015608);
ALTER TABLE ONLY public.federation_logins ALTER COLUMN nonce SET (pg_attver=46015608);
ALTER TABLE ONLY public.federation_logins ALTER COLUMN verifier SET (pg_attver=46015608);
ALTER TABLE ONLY public.federation_logins ALTER COLUMN continuation SET (pg_attver=46015608);
ALTER TABLE ONLY public.federation_logins ALTER COLUMN expires_at SET (pg_attver=46015608);
ALTER TABLE ONLY public.federation_logins ALTER COLUMN created_at SET (pg_attver=46015608);

--
-- Name: federation_tenant_sessions; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.federation_tenant_sessions (
    session_id uuid NOT NULL,
    upstream_session_id uuid NOT NULL,
    tenant_id text NOT NULL
);
ALTER TABLE ONLY public.federation_tenant_sessions ALTER COLUMN session_id SET (pg_attver=46080672);
ALTER TABLE ONLY public.federation_tenant_sessions ALTER COLUMN upstream_session_id SET (pg_attver=46080672);
ALTER TABLE ONLY public.federation_tenant_sessions ALTER COLUMN tenant_id SET (pg_attver=46080672);

--
-- Name: federation_tenants; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.federation_tenants (
    tenant_id text NOT NULL,
    org_id uuid NOT NULL,
    origin text NOT NULL,
    token_hash text NOT NULL,
    active boolean DEFAULT true NOT NULL
);
ALTER TABLE ONLY public.federation_tenants ALTER COLUMN tenant_id SET (pg_attver=46033464);
ALTER TABLE ONLY public.federation_tenants ALTER COLUMN org_id SET (pg_attver=46033464);
ALTER TABLE ONLY public.federation_tenants ALTER COLUMN origin SET (pg_attver=46033464);
ALTER TABLE ONLY public.federation_tenants ALTER COLUMN token_hash SET (pg_attver=46033464);
ALTER TABLE ONLY public.federation_tenants ALTER COLUMN active SET (pg_attver=46033464);

--
-- Name: git_authorization_codes; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.git_authorization_codes (
    code_hash text NOT NULL,
    connection_id uuid NOT NULL,
    client_id text NOT NULL,
    redirect_uri text NOT NULL,
    code_challenge text NOT NULL,
    expires_at timestamp with time zone DEFAULT (now() + '00:05:00'::interval) NOT NULL
);
ALTER TABLE ONLY public.git_authorization_codes ALTER COLUMN code_hash SET (pg_attver=53258544);
ALTER TABLE ONLY public.git_authorization_codes ALTER COLUMN connection_id SET (pg_attver=53258544);
ALTER TABLE ONLY public.git_authorization_codes ALTER COLUMN client_id SET (pg_attver=53258544);
ALTER TABLE ONLY public.git_authorization_codes ALTER COLUMN redirect_uri SET (pg_attver=53258544);
ALTER TABLE ONLY public.git_authorization_codes ALTER COLUMN code_challenge SET (pg_attver=53258544);
ALTER TABLE ONLY public.git_authorization_codes ALTER COLUMN expires_at SET (pg_attver=53258544);

--
-- Name: git_connections; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.git_connections (
    id uuid NOT NULL,
    actor_id uuid NOT NULL,
    label text NOT NULL,
    ceiling text NOT NULL,
    issued_by text NOT NULL,
    client_id text,
    token_hash text,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    expires_at timestamp with time zone NOT NULL,
    last_used_at timestamp with time zone,
    last_used_address text,
    revoked_at timestamp with time zone,
    CONSTRAINT git_connections_ceiling_check CHECK ((ceiling = ANY (ARRAY['read'::text, 'write'::text]))),
    CONSTRAINT git_connections_issued_by_check CHECK ((issued_by = ANY (ARRAY['browser'::text, 'device'::text, 'settings'::text]))),
    CONSTRAINT git_connections_label_check CHECK (((length(label) >= 1) AND (length(label) <= 120)))
);
ALTER TABLE ONLY public.git_connections ALTER COLUMN id SET (pg_attver=53226472);
ALTER TABLE ONLY public.git_connections ALTER COLUMN actor_id SET (pg_attver=53226472);
ALTER TABLE ONLY public.git_connections ALTER COLUMN label SET (pg_attver=53226472);
ALTER TABLE ONLY public.git_connections ALTER COLUMN ceiling SET (pg_attver=53226472);
ALTER TABLE ONLY public.git_connections ALTER COLUMN issued_by SET (pg_attver=53226472);
ALTER TABLE ONLY public.git_connections ALTER COLUMN client_id SET (pg_attver=53226472);
ALTER TABLE ONLY public.git_connections ALTER COLUMN token_hash SET (pg_attver=53226472);
ALTER TABLE ONLY public.git_connections ALTER COLUMN created_at SET (pg_attver=53226472);
ALTER TABLE ONLY public.git_connections ALTER COLUMN expires_at SET (pg_attver=53226472);
ALTER TABLE ONLY public.git_connections ALTER COLUMN last_used_at SET (pg_attver=53226472);
ALTER TABLE ONLY public.git_connections ALTER COLUMN last_used_address SET (pg_attver=53226472);
ALTER TABLE ONLY public.git_connections ALTER COLUMN revoked_at SET (pg_attver=53226472);

--
-- Name: git_device_codes; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.git_device_codes (
    device_code_hash text NOT NULL,
    user_code_hash text NOT NULL,
    client_id text NOT NULL,
    ceiling text NOT NULL,
    label text,
    requested_address text,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    expires_at timestamp with time zone DEFAULT (now() + '00:10:00'::interval) NOT NULL,
    interval_seconds bigint DEFAULT 5 NOT NULL,
    polled_at timestamp with time zone,
    connection_id uuid,
    denied_at timestamp with time zone,
    CONSTRAINT git_device_codes_ceiling_check CHECK ((ceiling = ANY (ARRAY['read'::text, 'write'::text]))),
    CONSTRAINT git_device_codes_check CHECK (((connection_id IS NULL) OR (denied_at IS NULL))),
    CONSTRAINT git_device_codes_interval_seconds_check CHECK (((interval_seconds >= 5) AND (interval_seconds <= 60))),
    CONSTRAINT git_device_codes_label_check CHECK (((length(label) >= 1) AND (length(label) <= 120)))
);
ALTER TABLE ONLY public.git_device_codes ALTER COLUMN device_code_hash SET (pg_attver=53279496);
ALTER TABLE ONLY public.git_device_codes ALTER COLUMN user_code_hash SET (pg_attver=53279496);
ALTER TABLE ONLY public.git_device_codes ALTER COLUMN client_id SET (pg_attver=53279496);
ALTER TABLE ONLY public.git_device_codes ALTER COLUMN ceiling SET (pg_attver=53279496);
ALTER TABLE ONLY public.git_device_codes ALTER COLUMN label SET (pg_attver=53279496);
ALTER TABLE ONLY public.git_device_codes ALTER COLUMN requested_address SET (pg_attver=53279496);
ALTER TABLE ONLY public.git_device_codes ALTER COLUMN created_at SET (pg_attver=53279496);
ALTER TABLE ONLY public.git_device_codes ALTER COLUMN expires_at SET (pg_attver=53279496);
ALTER TABLE ONLY public.git_device_codes ALTER COLUMN interval_seconds SET (pg_attver=53279496);
ALTER TABLE ONLY public.git_device_codes ALTER COLUMN polled_at SET (pg_attver=53279496);
ALTER TABLE ONLY public.git_device_codes ALTER COLUMN connection_id SET (pg_attver=53279496);
ALTER TABLE ONLY public.git_device_codes ALTER COLUMN denied_at SET (pg_attver=53279496);

--
-- Name: github_device_codes; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.github_device_codes (
    org_id uuid NOT NULL,
    user_id uuid NOT NULL,
    handle text NOT NULL,
    poll_seconds integer NOT NULL,
    expires_at timestamp with time zone NOT NULL,
    next_poll_at timestamp with time zone NOT NULL,
    status text DEFAULT 'waiting'::text NOT NULL,
    detail text DEFAULT ''::text NOT NULL,
    CONSTRAINT github_device_codes_status_check CHECK ((status = ANY (ARRAY['waiting'::text, 'expired'::text, 'failed'::text])))
);
ALTER TABLE ONLY public.github_device_codes ALTER COLUMN org_id SET (pg_attver=52061360);
ALTER TABLE ONLY public.github_device_codes ALTER COLUMN user_id SET (pg_attver=52061360);
ALTER TABLE ONLY public.github_device_codes ALTER COLUMN handle SET (pg_attver=52061360);
ALTER TABLE ONLY public.github_device_codes ALTER COLUMN poll_seconds SET (pg_attver=52061360);
ALTER TABLE ONLY public.github_device_codes ALTER COLUMN expires_at SET (pg_attver=52061360);
ALTER TABLE ONLY public.github_device_codes ALTER COLUMN next_poll_at SET (pg_attver=52061360);
ALTER TABLE ONLY public.github_device_codes ALTER COLUMN status SET (pg_attver=52061360);
ALTER TABLE ONLY public.github_device_codes ALTER COLUMN detail SET (pg_attver=52061360);

--
-- Name: github_flows; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.github_flows (
    state_hash text NOT NULL,
    user_id uuid NOT NULL,
    org_id uuid,
    purpose text NOT NULL,
    installation_id bigint,
    return_to text DEFAULT 'github'::text NOT NULL,
    expires_at timestamp with time zone NOT NULL,
    CONSTRAINT github_flows_check CHECK (((purpose = 'install'::text) = (org_id IS NOT NULL)))
);
ALTER TABLE ONLY public.github_flows ALTER COLUMN state_hash SET (pg_attver=49944552);
ALTER TABLE ONLY public.github_flows ALTER COLUMN user_id SET (pg_attver=49944552);
ALTER TABLE ONLY public.github_flows ALTER COLUMN org_id SET (pg_attver=49944552);
ALTER TABLE ONLY public.github_flows ALTER COLUMN purpose SET (pg_attver=49944552);
ALTER TABLE ONLY public.github_flows ALTER COLUMN installation_id SET (pg_attver=49944552);
ALTER TABLE ONLY public.github_flows ALTER COLUMN return_to SET (pg_attver=49944552);
ALTER TABLE ONLY public.github_flows ALTER COLUMN expires_at SET (pg_attver=49944552);

--
-- Name: github_installations; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.github_installations (
    org_id uuid NOT NULL,
    installation_id bigint NOT NULL,
    account_login text NOT NULL,
    account_type text NOT NULL,
    connected_by uuid,
    connected_at timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY public.github_installations ALTER COLUMN org_id SET (pg_attver=49971368);
ALTER TABLE ONLY public.github_installations ALTER COLUMN installation_id SET (pg_attver=49971368);
ALTER TABLE ONLY public.github_installations ALTER COLUMN account_login SET (pg_attver=49971368);
ALTER TABLE ONLY public.github_installations ALTER COLUMN account_type SET (pg_attver=49971368);
ALTER TABLE ONLY public.github_installations ALTER COLUMN connected_by SET (pg_attver=49971368);
ALTER TABLE ONLY public.github_installations ALTER COLUMN connected_at SET (pg_attver=49971368);

--
-- Name: identity_administrators; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.identity_administrators (
    identity_id uuid NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY public.identity_administrators ALTER COLUMN identity_id SET (pg_attver=49615040);
ALTER TABLE ONLY public.identity_administrators ALTER COLUMN created_at SET (pg_attver=49615040);

--
-- Name: identity_enrollment_flows; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.identity_enrollment_flows (
    id_hash text NOT NULL,
    session_id uuid NOT NULL,
    subject text NOT NULL,
    kind text NOT NULL,
    provider_id text,
    expires_at timestamp with time zone DEFAULT (now() + '00:05:00'::interval) NOT NULL,
    CONSTRAINT identity_enrollment_flows_kind_check CHECK ((kind = ANY (ARRAY['passkey'::text, 'totp'::text, 'provider'::text])))
);
ALTER TABLE ONLY public.identity_enrollment_flows ALTER COLUMN id_hash SET (pg_attver=49630424);
ALTER TABLE ONLY public.identity_enrollment_flows ALTER COLUMN session_id SET (pg_attver=49630424);
ALTER TABLE ONLY public.identity_enrollment_flows ALTER COLUMN subject SET (pg_attver=49630424);
ALTER TABLE ONLY public.identity_enrollment_flows ALTER COLUMN kind SET (pg_attver=49630424);
ALTER TABLE ONLY public.identity_enrollment_flows ALTER COLUMN provider_id SET (pg_attver=49630424);
ALTER TABLE ONLY public.identity_enrollment_flows ALTER COLUMN expires_at SET (pg_attver=49630424);

--
-- Name: identity_invitations; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.identity_invitations (
    id uuid NOT NULL,
    org_id uuid NOT NULL,
    issuer text NOT NULL,
    subject text NOT NULL,
    invited_by uuid NOT NULL,
    expires_at timestamp with time zone,
    revoked_at timestamp with time zone,
    proof_required boolean DEFAULT false NOT NULL,
    email text,
    join_token_hash text,
    issued_at timestamp with time zone DEFAULT now() NOT NULL,
    projects uuid[],
    tier smallint,
    note text,
    scope_join_token_hash text
);
ALTER TABLE ONLY public.identity_invitations ALTER COLUMN id SET (pg_attver=49543728);
ALTER TABLE ONLY public.identity_invitations ALTER COLUMN org_id SET (pg_attver=49543728);
ALTER TABLE ONLY public.identity_invitations ALTER COLUMN issuer SET (pg_attver=49543728);
ALTER TABLE ONLY public.identity_invitations ALTER COLUMN subject SET (pg_attver=49543728);
ALTER TABLE ONLY public.identity_invitations ALTER COLUMN invited_by SET (pg_attver=49543728);
ALTER TABLE ONLY public.identity_invitations ALTER COLUMN expires_at SET (pg_attver=49543728);
ALTER TABLE ONLY public.identity_invitations ALTER COLUMN revoked_at SET (pg_attver=49543728);
ALTER TABLE ONLY public.identity_invitations ALTER COLUMN proof_required SET (pg_attver=52466592);
ALTER TABLE ONLY public.identity_invitations ALTER COLUMN email SET (pg_attver=52467864);
ALTER TABLE ONLY public.identity_invitations ALTER COLUMN join_token_hash SET (pg_attver=52468304);
ALTER TABLE ONLY public.identity_invitations ALTER COLUMN issued_at SET (pg_attver=52498048);
ALTER TABLE ONLY public.identity_invitations ALTER COLUMN projects SET (pg_attver=55416120);
ALTER TABLE ONLY public.identity_invitations ALTER COLUMN tier SET (pg_attver=55416648);
ALTER TABLE ONLY public.identity_invitations ALTER COLUMN note SET (pg_attver=55417088);
ALTER TABLE ONLY public.identity_invitations ALTER COLUMN scope_join_token_hash SET (pg_attver=55417528);

--
-- Name: identity_join_requests; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.identity_join_requests (
    binding_hash text NOT NULL,
    issuer text NOT NULL,
    subject text NOT NULL,
    token_hash text NOT NULL,
    expires_at timestamp with time zone DEFAULT (now() + '00:10:00'::interval) NOT NULL
);
ALTER TABLE ONLY public.identity_join_requests ALTER COLUMN binding_hash SET (pg_attver=52470560);
ALTER TABLE ONLY public.identity_join_requests ALTER COLUMN issuer SET (pg_attver=52470560);
ALTER TABLE ONLY public.identity_join_requests ALTER COLUMN subject SET (pg_attver=52470560);
ALTER TABLE ONLY public.identity_join_requests ALTER COLUMN token_hash SET (pg_attver=52470560);
ALTER TABLE ONLY public.identity_join_requests ALTER COLUMN expires_at SET (pg_attver=52470560);

--
-- Name: identity_login_flows; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.identity_login_flows (
    id_hash text NOT NULL,
    binding_hash text NOT NULL,
    provider_session_id text NOT NULL,
    provider_session_token text NOT NULL,
    auth_request text,
    expires_at timestamp with time zone DEFAULT (now() + '00:05:00'::interval) NOT NULL,
    return_path text
);
ALTER TABLE ONLY public.identity_login_flows ALTER COLUMN id_hash SET (pg_attver=49578200);
ALTER TABLE ONLY public.identity_login_flows ALTER COLUMN binding_hash SET (pg_attver=49578200);
ALTER TABLE ONLY public.identity_login_flows ALTER COLUMN provider_session_id SET (pg_attver=49578200);
ALTER TABLE ONLY public.identity_login_flows ALTER COLUMN provider_session_token SET (pg_attver=49578200);
ALTER TABLE ONLY public.identity_login_flows ALTER COLUMN auth_request SET (pg_attver=49578200);
ALTER TABLE ONLY public.identity_login_flows ALTER COLUMN expires_at SET (pg_attver=49578200);
ALTER TABLE ONLY public.identity_login_flows ALTER COLUMN return_path SET (pg_attver=52144864);

--
-- Name: identity_migration_plans; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.identity_migration_plans (
    id_hash text NOT NULL,
    session_id uuid NOT NULL,
    user_id uuid NOT NULL,
    org_id uuid NOT NULL,
    credential_fingerprint text NOT NULL,
    issuer text NOT NULL,
    action text NOT NULL,
    subject text NOT NULL,
    recovery boolean DEFAULT false NOT NULL,
    expires_at timestamp with time zone DEFAULT (now() + '00:05:00'::interval) NOT NULL,
    CONSTRAINT identity_migration_plans_action_check CHECK ((action = ANY (ARRAY['import'::text, 'bind'::text])))
);
ALTER TABLE ONLY public.identity_migration_plans ALTER COLUMN id_hash SET (pg_attver=49656624);
ALTER TABLE ONLY public.identity_migration_plans ALTER COLUMN session_id SET (pg_attver=49656624);
ALTER TABLE ONLY public.identity_migration_plans ALTER COLUMN user_id SET (pg_attver=49656624);
ALTER TABLE ONLY public.identity_migration_plans ALTER COLUMN org_id SET (pg_attver=49656624);
ALTER TABLE ONLY public.identity_migration_plans ALTER COLUMN credential_fingerprint SET (pg_attver=49656624);
ALTER TABLE ONLY public.identity_migration_plans ALTER COLUMN issuer SET (pg_attver=49656624);
ALTER TABLE ONLY public.identity_migration_plans ALTER COLUMN action SET (pg_attver=49656624);
ALTER TABLE ONLY public.identity_migration_plans ALTER COLUMN subject SET (pg_attver=49656624);
ALTER TABLE ONLY public.identity_migration_plans ALTER COLUMN recovery SET (pg_attver=49656624);
ALTER TABLE ONLY public.identity_migration_plans ALTER COLUMN expires_at SET (pg_attver=49656624);

--
-- Name: identity_providers; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.identity_providers (
    id text NOT NULL,
    org_id uuid NOT NULL,
    name text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY public.identity_providers ALTER COLUMN id SET (pg_attver=49597128);
ALTER TABLE ONLY public.identity_providers ALTER COLUMN org_id SET (pg_attver=49597128);
ALTER TABLE ONLY public.identity_providers ALTER COLUMN name SET (pg_attver=49597128);
ALTER TABLE ONLY public.identity_providers ALTER COLUMN created_at SET (pg_attver=49597128);

--
-- Name: intelligence_channel_bindings; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.intelligence_channel_bindings (
    id uuid NOT NULL,
    org_id uuid NOT NULL,
    connection_id uuid NOT NULL,
    provider text NOT NULL,
    provider_workspace text NOT NULL,
    external_member_id text NOT NULL,
    actor_id uuid NOT NULL,
    resource_id uuid NOT NULL,
    created_by uuid NOT NULL,
    revoked_at timestamp with time zone,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    email_confirmation_epoch bigint DEFAULT 1 NOT NULL
);
ALTER TABLE ONLY public.intelligence_channel_bindings ALTER COLUMN id SET (pg_attver=46878640);
ALTER TABLE ONLY public.intelligence_channel_bindings ALTER COLUMN org_id SET (pg_attver=46878640);
ALTER TABLE ONLY public.intelligence_channel_bindings ALTER COLUMN connection_id SET (pg_attver=46878640);
ALTER TABLE ONLY public.intelligence_channel_bindings ALTER COLUMN provider SET (pg_attver=46878640);
ALTER TABLE ONLY public.intelligence_channel_bindings ALTER COLUMN provider_workspace SET (pg_attver=46878640);
ALTER TABLE ONLY public.intelligence_channel_bindings ALTER COLUMN external_member_id SET (pg_attver=46878640);
ALTER TABLE ONLY public.intelligence_channel_bindings ALTER COLUMN actor_id SET (pg_attver=46878640);
ALTER TABLE ONLY public.intelligence_channel_bindings ALTER COLUMN resource_id SET (pg_attver=46878640);
ALTER TABLE ONLY public.intelligence_channel_bindings ALTER COLUMN created_by SET (pg_attver=46878640);
ALTER TABLE ONLY public.intelligence_channel_bindings ALTER COLUMN revoked_at SET (pg_attver=46878640);
ALTER TABLE ONLY public.intelligence_channel_bindings ALTER COLUMN created_at SET (pg_attver=46878640);
ALTER TABLE ONLY public.intelligence_channel_bindings ALTER COLUMN email_confirmation_epoch SET (pg_attver=49434648);

--
-- Name: intelligence_channel_cursors; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.intelligence_channel_cursors (
    org_id uuid NOT NULL,
    connection_id uuid NOT NULL,
    uid_validity bigint NOT NULL,
    after_uid bigint DEFAULT 0 NOT NULL
);
ALTER TABLE ONLY public.intelligence_channel_cursors ALTER COLUMN org_id SET (pg_attver=46919672);
ALTER TABLE ONLY public.intelligence_channel_cursors ALTER COLUMN connection_id SET (pg_attver=46919672);
ALTER TABLE ONLY public.intelligence_channel_cursors ALTER COLUMN uid_validity SET (pg_attver=46919672);
ALTER TABLE ONLY public.intelligence_channel_cursors ALTER COLUMN after_uid SET (pg_attver=46919672);

--
-- Name: intelligence_channel_threads; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.intelligence_channel_threads (
    org_id uuid NOT NULL,
    connection_id uuid NOT NULL,
    provider_workspace text NOT NULL,
    thread_key text NOT NULL,
    resource_id uuid NOT NULL,
    conversation_id uuid,
    initiating_actor_id uuid NOT NULL,
    audience uuid[] NOT NULL,
    quiet_until timestamp with time zone,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    last_notice text,
    open_question uuid,
    origin_channel text,
    origin_thread text,
    notice_card jsonb,
    external boolean DEFAULT true NOT NULL
);
ALTER TABLE ONLY public.intelligence_channel_threads ALTER COLUMN org_id SET (pg_attver=46901712);
ALTER TABLE ONLY public.intelligence_channel_threads ALTER COLUMN connection_id SET (pg_attver=46901712);
ALTER TABLE ONLY public.intelligence_channel_threads ALTER COLUMN provider_workspace SET (pg_attver=46901712);
ALTER TABLE ONLY public.intelligence_channel_threads ALTER COLUMN thread_key SET (pg_attver=46901712);
ALTER TABLE ONLY public.intelligence_channel_threads ALTER COLUMN resource_id SET (pg_attver=46901712);
ALTER TABLE ONLY public.intelligence_channel_threads ALTER COLUMN conversation_id SET (pg_attver=46901712);
ALTER TABLE ONLY public.intelligence_channel_threads ALTER COLUMN initiating_actor_id SET (pg_attver=46901712);
ALTER TABLE ONLY public.intelligence_channel_threads ALTER COLUMN audience SET (pg_attver=46901712);
ALTER TABLE ONLY public.intelligence_channel_threads ALTER COLUMN quiet_until SET (pg_attver=46901712);
ALTER TABLE ONLY public.intelligence_channel_threads ALTER COLUMN created_at SET (pg_attver=46901712);
ALTER TABLE ONLY public.intelligence_channel_threads ALTER COLUMN last_notice SET (pg_attver=52820976);
ALTER TABLE ONLY public.intelligence_channel_threads ALTER COLUMN open_question SET (pg_attver=52821488);
ALTER TABLE ONLY public.intelligence_channel_threads ALTER COLUMN origin_channel SET (pg_attver=52821936);
ALTER TABLE ONLY public.intelligence_channel_threads ALTER COLUMN origin_thread SET (pg_attver=52822408);
ALTER TABLE ONLY public.intelligence_channel_threads ALTER COLUMN notice_card SET (pg_attver=53750992);
ALTER TABLE ONLY public.intelligence_channel_threads ALTER COLUMN external SET (pg_attver=54993608);

--
-- Name: intelligence_connection_requests; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.intelligence_connection_requests (
    id uuid NOT NULL,
    org_id uuid NOT NULL,
    actor_id uuid NOT NULL,
    project_id uuid NOT NULL,
    ownership text NOT NULL,
    provider text NOT NULL,
    audience uuid[] NOT NULL,
    policy_revision bigint NOT NULL,
    operation_id text NOT NULL,
    request_hash text NOT NULL,
    state text DEFAULT 'pending'::text NOT NULL,
    connection_id uuid,
    authorized_by uuid,
    expires_at timestamp with time zone DEFAULT (now() + '1 day'::interval) NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT intelligence_connection_requests_ownership_check CHECK ((ownership = ANY (ARRAY['personal'::text, 'organization'::text]))),
    CONSTRAINT intelligence_connection_requests_state_check CHECK ((state = ANY (ARRAY['pending'::text, 'authorized'::text, 'denied'::text, 'expired'::text])))
);
ALTER TABLE ONLY public.intelligence_connection_requests ALTER COLUMN id SET (pg_attver=47043472);
ALTER TABLE ONLY public.intelligence_connection_requests ALTER COLUMN org_id SET (pg_attver=47043472);
ALTER TABLE ONLY public.intelligence_connection_requests ALTER COLUMN actor_id SET (pg_attver=47043472);
ALTER TABLE ONLY public.intelligence_connection_requests ALTER COLUMN project_id SET (pg_attver=47043472);
ALTER TABLE ONLY public.intelligence_connection_requests ALTER COLUMN ownership SET (pg_attver=47043472);
ALTER TABLE ONLY public.intelligence_connection_requests ALTER COLUMN provider SET (pg_attver=47043472);
ALTER TABLE ONLY public.intelligence_connection_requests ALTER COLUMN audience SET (pg_attver=47043472);
ALTER TABLE ONLY public.intelligence_connection_requests ALTER COLUMN policy_revision SET (pg_attver=47043472);
ALTER TABLE ONLY public.intelligence_connection_requests ALTER COLUMN operation_id SET (pg_attver=47043472);
ALTER TABLE ONLY public.intelligence_connection_requests ALTER COLUMN request_hash SET (pg_attver=47043472);
ALTER TABLE ONLY public.intelligence_connection_requests ALTER COLUMN state SET (pg_attver=47043472);
ALTER TABLE ONLY public.intelligence_connection_requests ALTER COLUMN connection_id SET (pg_attver=47043472);
ALTER TABLE ONLY public.intelligence_connection_requests ALTER COLUMN authorized_by SET (pg_attver=47043472);
ALTER TABLE ONLY public.intelligence_connection_requests ALTER COLUMN expires_at SET (pg_attver=47043472);
ALTER TABLE ONLY public.intelligence_connection_requests ALTER COLUMN created_at SET (pg_attver=47043472);

--
-- Name: intelligence_context_sources; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.intelligence_context_sources (
    org_id uuid NOT NULL,
    conversation_id uuid NOT NULL,
    source_id uuid NOT NULL,
    source_version bigint NOT NULL,
    actor_id uuid NOT NULL,
    policy_revision bigint NOT NULL,
    observed_at timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY public.intelligence_context_sources ALTER COLUMN org_id SET (pg_attver=46959144);
ALTER TABLE ONLY public.intelligence_context_sources ALTER COLUMN conversation_id SET (pg_attver=46959144);
ALTER TABLE ONLY public.intelligence_context_sources ALTER COLUMN source_id SET (pg_attver=46959144);
ALTER TABLE ONLY public.intelligence_context_sources ALTER COLUMN source_version SET (pg_attver=46959144);
ALTER TABLE ONLY public.intelligence_context_sources ALTER COLUMN actor_id SET (pg_attver=46959144);
ALTER TABLE ONLY public.intelligence_context_sources ALTER COLUMN policy_revision SET (pg_attver=46959144);
ALTER TABLE ONLY public.intelligence_context_sources ALTER COLUMN observed_at SET (pg_attver=46959144);

--
-- Name: intelligence_edges; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.intelligence_edges (
    from_id uuid NOT NULL,
    to_id uuid NOT NULL,
    relation text NOT NULL,
    source_version bigint,
    actor_id uuid NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT intelligence_edges_check CHECK ((from_id <> to_id)),
    CONSTRAINT intelligence_edges_relation_check CHECK (((length(relation) >= 1) AND (length(relation) <= 80)))
);
ALTER TABLE ONLY public.intelligence_edges ALTER COLUMN from_id SET (pg_attver=46553408);
ALTER TABLE ONLY public.intelligence_edges ALTER COLUMN to_id SET (pg_attver=46553408);
ALTER TABLE ONLY public.intelligence_edges ALTER COLUMN relation SET (pg_attver=46553408);
ALTER TABLE ONLY public.intelligence_edges ALTER COLUMN source_version SET (pg_attver=46553408);
ALTER TABLE ONLY public.intelligence_edges ALTER COLUMN actor_id SET (pg_attver=46553408);
ALTER TABLE ONLY public.intelligence_edges ALTER COLUMN created_at SET (pg_attver=46553408);

--
-- Name: intelligence_events; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.intelligence_events (
    id uuid NOT NULL,
    cursor bigint NOT NULL,
    org_id uuid NOT NULL,
    resource_id uuid NOT NULL,
    producer text NOT NULL,
    operation_id text NOT NULL,
    direction text NOT NULL,
    kind text NOT NULL,
    connection_id uuid,
    provider_message_id text,
    thread_key text,
    body_digest text,
    payload_hash text NOT NULL,
    payload jsonb NOT NULL,
    state text DEFAULT 'queued'::text NOT NULL,
    attempts integer DEFAULT 0 NOT NULL,
    lease_id uuid,
    lease_owner uuid,
    lease_until timestamp with time zone,
    receipt jsonb,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    context jsonb DEFAULT '{}'::jsonb NOT NULL,
    CONSTRAINT intelligence_events_attempts_check CHECK (((attempts >= 0) AND (attempts <= 5))),
    CONSTRAINT intelligence_events_direction_check CHECK ((direction = ANY (ARRAY['inbox'::text, 'outbox'::text, 'observe'::text]))),
    CONSTRAINT intelligence_events_state_check CHECK ((state = ANY (ARRAY['queued'::text, 'leased'::text, 'complete'::text, 'unknown'::text, 'suppressed'::text])))
);
ALTER TABLE ONLY public.intelligence_events ALTER COLUMN id SET (pg_attver=46827824);
ALTER TABLE ONLY public.intelligence_events ALTER COLUMN cursor SET (pg_attver=46827824);
ALTER TABLE ONLY public.intelligence_events ALTER COLUMN org_id SET (pg_attver=46827824);
ALTER TABLE ONLY public.intelligence_events ALTER COLUMN resource_id SET (pg_attver=46827824);
ALTER TABLE ONLY public.intelligence_events ALTER COLUMN producer SET (pg_attver=46827824);
ALTER TABLE ONLY public.intelligence_events ALTER COLUMN operation_id SET (pg_attver=46827824);
ALTER TABLE ONLY public.intelligence_events ALTER COLUMN direction SET (pg_attver=46827824);
ALTER TABLE ONLY public.intelligence_events ALTER COLUMN kind SET (pg_attver=46827824);
ALTER TABLE ONLY public.intelligence_events ALTER COLUMN connection_id SET (pg_attver=46827824);
ALTER TABLE ONLY public.intelligence_events ALTER COLUMN provider_message_id SET (pg_attver=46827824);
ALTER TABLE ONLY public.intelligence_events ALTER COLUMN thread_key SET (pg_attver=46827824);
ALTER TABLE ONLY public.intelligence_events ALTER COLUMN body_digest SET (pg_attver=46827824);
ALTER TABLE ONLY public.intelligence_events ALTER COLUMN payload_hash SET (pg_attver=46827824);
ALTER TABLE ONLY public.intelligence_events ALTER COLUMN payload SET (pg_attver=46827824);
ALTER TABLE ONLY public.intelligence_events ALTER COLUMN state SET (pg_attver=46827824);
ALTER TABLE ONLY public.intelligence_events ALTER COLUMN attempts SET (pg_attver=46827824);
ALTER TABLE ONLY public.intelligence_events ALTER COLUMN lease_id SET (pg_attver=46827824);
ALTER TABLE ONLY public.intelligence_events ALTER COLUMN lease_owner SET (pg_attver=46827824);
ALTER TABLE ONLY public.intelligence_events ALTER COLUMN lease_until SET (pg_attver=46827824);
ALTER TABLE ONLY public.intelligence_events ALTER COLUMN receipt SET (pg_attver=46827824);
ALTER TABLE ONLY public.intelligence_events ALTER COLUMN created_at SET (pg_attver=46827824);
ALTER TABLE ONLY public.intelligence_events ALTER COLUMN updated_at SET (pg_attver=46827824);
ALTER TABLE ONLY public.intelligence_events ALTER COLUMN context SET (pg_attver=46827824);

--
-- Name: intelligence_events_cursor_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.intelligence_events_cursor_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

--
-- Name: intelligence_events_cursor_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.intelligence_events_cursor_seq OWNED BY public.intelligence_events.cursor;

--
-- Name: intelligence_external_native_sessions; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.intelligence_external_native_sessions (
    conversation_id uuid NOT NULL,
    external_grant_id uuid NOT NULL,
    org_id uuid NOT NULL,
    actor_id uuid NOT NULL,
    project_id uuid NOT NULL,
    root_session_id text NOT NULL,
    runtime_url text NOT NULL,
    application_revision text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT intelligence_external_native_sessions_root_session_id_check CHECK (((length(root_session_id) >= 1) AND (length(root_session_id) <= 256)))
);
ALTER TABLE ONLY public.intelligence_external_native_sessions ALTER COLUMN conversation_id SET (pg_attver=47217232);
ALTER TABLE ONLY public.intelligence_external_native_sessions ALTER COLUMN external_grant_id SET (pg_attver=47217232);
ALTER TABLE ONLY public.intelligence_external_native_sessions ALTER COLUMN org_id SET (pg_attver=47217232);
ALTER TABLE ONLY public.intelligence_external_native_sessions ALTER COLUMN actor_id SET (pg_attver=47217232);
ALTER TABLE ONLY public.intelligence_external_native_sessions ALTER COLUMN project_id SET (pg_attver=47217232);
ALTER TABLE ONLY public.intelligence_external_native_sessions ALTER COLUMN root_session_id SET (pg_attver=47217232);
ALTER TABLE ONLY public.intelligence_external_native_sessions ALTER COLUMN runtime_url SET (pg_attver=47217232);
ALTER TABLE ONLY public.intelligence_external_native_sessions ALTER COLUMN application_revision SET (pg_attver=47217232);
ALTER TABLE ONLY public.intelligence_external_native_sessions ALTER COLUMN created_at SET (pg_attver=47217232);

--
-- Name: intelligence_goal_evidence; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.intelligence_goal_evidence (
    id uuid NOT NULL,
    goal_id uuid NOT NULL,
    source_id uuid NOT NULL,
    source_version bigint NOT NULL,
    body text NOT NULL,
    actor_id uuid NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT intelligence_goal_evidence_body_check CHECK (((length(body) >= 1) AND (length(body) <= 8000)))
);
ALTER TABLE ONLY public.intelligence_goal_evidence ALTER COLUMN id SET (pg_attver=46595960);
ALTER TABLE ONLY public.intelligence_goal_evidence ALTER COLUMN goal_id SET (pg_attver=46595960);
ALTER TABLE ONLY public.intelligence_goal_evidence ALTER COLUMN source_id SET (pg_attver=46595960);
ALTER TABLE ONLY public.intelligence_goal_evidence ALTER COLUMN source_version SET (pg_attver=46595960);
ALTER TABLE ONLY public.intelligence_goal_evidence ALTER COLUMN body SET (pg_attver=46595960);
ALTER TABLE ONLY public.intelligence_goal_evidence ALTER COLUMN actor_id SET (pg_attver=46595960);
ALTER TABLE ONLY public.intelligence_goal_evidence ALTER COLUMN created_at SET (pg_attver=46595960);

--
-- Name: intelligence_guidance_pins; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.intelligence_guidance_pins (
    org_id uuid NOT NULL,
    conversation_id uuid NOT NULL,
    execution_id text NOT NULL,
    skill_id uuid NOT NULL,
    revision bigint NOT NULL,
    actor_id uuid NOT NULL,
    policy_revision bigint NOT NULL,
    first_served_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT intelligence_guidance_pins_execution_id_check CHECK (((length(execution_id) >= 1) AND (length(execution_id) <= 256)))
);
ALTER TABLE ONLY public.intelligence_guidance_pins ALTER COLUMN org_id SET (pg_attver=47023752);
ALTER TABLE ONLY public.intelligence_guidance_pins ALTER COLUMN conversation_id SET (pg_attver=47023752);
ALTER TABLE ONLY public.intelligence_guidance_pins ALTER COLUMN execution_id SET (pg_attver=47023752);
ALTER TABLE ONLY public.intelligence_guidance_pins ALTER COLUMN skill_id SET (pg_attver=47023752);
ALTER TABLE ONLY public.intelligence_guidance_pins ALTER COLUMN revision SET (pg_attver=47023752);
ALTER TABLE ONLY public.intelligence_guidance_pins ALTER COLUMN actor_id SET (pg_attver=47023752);
ALTER TABLE ONLY public.intelligence_guidance_pins ALTER COLUMN policy_revision SET (pg_attver=47023752);
ALTER TABLE ONLY public.intelligence_guidance_pins ALTER COLUMN first_served_at SET (pg_attver=47023752);

--
-- Name: intelligence_native_inputs; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.intelligence_native_inputs (
    id uuid NOT NULL,
    org_id uuid NOT NULL,
    conversation_id uuid NOT NULL,
    session_id text NOT NULL,
    input_request_id text NOT NULL,
    input_event_id text NOT NULL,
    delivery_ids text[] NOT NULL,
    respondent_id uuid NOT NULL,
    target_id uuid NOT NULL,
    target_version bigint NOT NULL,
    audience uuid[] NOT NULL,
    policy_revision bigint NOT NULL,
    native_request jsonb NOT NULL,
    source_snapshot jsonb NOT NULL,
    state text DEFAULT 'pending'::text NOT NULL,
    reply_operation_id text,
    reply_value jsonb,
    replied_by uuid,
    replied_at timestamp with time zone,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT intelligence_native_inputs_check CHECK (((native_request ->> 'requestId'::text) = input_request_id)),
    CONSTRAINT intelligence_native_inputs_delivery_ids_check CHECK (((cardinality(delivery_ids) >= 0) AND (cardinality(delivery_ids) <= 100))),
    CONSTRAINT intelligence_native_inputs_input_event_id_check CHECK (((length(input_event_id) >= 1) AND (length(input_event_id) <= 256))),
    CONSTRAINT intelligence_native_inputs_input_request_id_check CHECK (((length(input_request_id) >= 1) AND (length(input_request_id) <= 512))),
    CONSTRAINT intelligence_native_inputs_native_request_check CHECK ((jsonb_typeof(native_request) = 'object'::text)),
    CONSTRAINT intelligence_native_inputs_session_id_check CHECK (((length(session_id) >= 1) AND (length(session_id) <= 256))),
    CONSTRAINT intelligence_native_inputs_source_snapshot_check CHECK ((jsonb_typeof(source_snapshot) = 'array'::text)),
    CONSTRAINT intelligence_native_inputs_state_check CHECK ((state = ANY (ARRAY['pending'::text, 'submitted'::text, 'resolved'::text])))
);
ALTER TABLE ONLY public.intelligence_native_inputs ALTER COLUMN id SET (pg_attver=47073144);
ALTER TABLE ONLY public.intelligence_native_inputs ALTER COLUMN org_id SET (pg_attver=47073144);
ALTER TABLE ONLY public.intelligence_native_inputs ALTER COLUMN conversation_id SET (pg_attver=47073144);
ALTER TABLE ONLY public.intelligence_native_inputs ALTER COLUMN session_id SET (pg_attver=47073144);
ALTER TABLE ONLY public.intelligence_native_inputs ALTER COLUMN input_request_id SET (pg_attver=47073144);
ALTER TABLE ONLY public.intelligence_native_inputs ALTER COLUMN input_event_id SET (pg_attver=47073144);
ALTER TABLE ONLY public.intelligence_native_inputs ALTER COLUMN delivery_ids SET (pg_attver=47073144);
ALTER TABLE ONLY public.intelligence_native_inputs ALTER COLUMN respondent_id SET (pg_attver=47073144);
ALTER TABLE ONLY public.intelligence_native_inputs ALTER COLUMN target_id SET (pg_attver=47073144);
ALTER TABLE ONLY public.intelligence_native_inputs ALTER COLUMN target_version SET (pg_attver=47073144);
ALTER TABLE ONLY public.intelligence_native_inputs ALTER COLUMN audience SET (pg_attver=47073144);
ALTER TABLE ONLY public.intelligence_native_inputs ALTER COLUMN policy_revision SET (pg_attver=47073144);
ALTER TABLE ONLY public.intelligence_native_inputs ALTER COLUMN native_request SET (pg_attver=47073144);
ALTER TABLE ONLY public.intelligence_native_inputs ALTER COLUMN source_snapshot SET (pg_attver=47073144);
ALTER TABLE ONLY public.intelligence_native_inputs ALTER COLUMN state SET (pg_attver=47073144);
ALTER TABLE ONLY public.intelligence_native_inputs ALTER COLUMN reply_operation_id SET (pg_attver=47073144);
ALTER TABLE ONLY public.intelligence_native_inputs ALTER COLUMN reply_value SET (pg_attver=47073144);
ALTER TABLE ONLY public.intelligence_native_inputs ALTER COLUMN replied_by SET (pg_attver=47073144);
ALTER TABLE ONLY public.intelligence_native_inputs ALTER COLUMN replied_at SET (pg_attver=47073144);
ALTER TABLE ONLY public.intelligence_native_inputs ALTER COLUMN created_at SET (pg_attver=47073144);

--
-- Name: intelligence_organization_outbound_connections; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.intelligence_organization_outbound_connections (
    id uuid NOT NULL,
    org_id uuid NOT NULL,
    initial_binding_id uuid NOT NULL,
    provider_id text NOT NULL,
    provider jsonb NOT NULL,
    provider_hash text NOT NULL,
    source_id uuid NOT NULL,
    actor_ids uuid[] NOT NULL,
    audience uuid[] NOT NULL,
    policy_revision bigint NOT NULL,
    runtime_owner jsonb NOT NULL,
    requested_by uuid NOT NULL,
    authorized_by uuid,
    state text DEFAULT 'pending'::text NOT NULL,
    expires_at timestamp with time zone NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    responded_at timestamp with time zone,
    revoked_at timestamp with time zone,
    CONSTRAINT intelligence_organization_outbound_connecti_provider_hash_check CHECK ((length(provider_hash) = 64)),
    CONSTRAINT intelligence_organization_outbound_connection_provider_id_check CHECK (((length(provider_id) >= 1) AND (length(provider_id) <= 64))),
    CONSTRAINT intelligence_organization_outbound_connections_actor_ids_check CHECK (((cardinality(actor_ids) >= 1) AND (cardinality(actor_ids) <= 500) AND (array_position(actor_ids, NULL::uuid) IS NULL))),
    CONSTRAINT intelligence_organization_outbound_connections_audience_check CHECK (((cardinality(audience) >= 1) AND (cardinality(audience) <= 500) AND (array_position(audience, NULL::uuid) IS NULL))),
    CONSTRAINT intelligence_organization_outbound_connections_check CHECK ((requested_by = ANY (actor_ids))),
    CONSTRAINT intelligence_organization_outbound_connections_check1 CHECK (((authorized_by IS NULL) = (responded_at IS NULL))),
    CONSTRAINT intelligence_organization_outbound_connections_check2 CHECK (((state <> 'pending'::text) OR ((authorized_by IS NULL) AND (responded_at IS NULL) AND (revoked_at IS NULL)))),
    CONSTRAINT intelligence_organization_outbound_connections_check3 CHECK ((expires_at > created_at)),
    CONSTRAINT intelligence_organization_outbound_connections_check4 CHECK ((((state = ANY (ARRAY['approved'::text, 'denied'::text])) AND (authorized_by IS NOT NULL) AND (responded_at IS NOT NULL)) OR (state = ANY (ARRAY['pending'::text, 'revoked'::text])))),
    CONSTRAINT intelligence_organization_outbound_connections_check5 CHECK (((state <> 'revoked'::text) OR (revoked_at IS NOT NULL))),
    CONSTRAINT intelligence_organization_outbound_connections_provider_check CHECK ((jsonb_typeof(provider) = 'object'::text)),
    CONSTRAINT intelligence_organization_outbound_connections_state_check CHECK ((state = ANY (ARRAY['pending'::text, 'approved'::text, 'denied'::text, 'revoked'::text]))),
    CONSTRAINT organization_outbound_runtime_shape CHECK ((((jsonb_typeof(runtime_owner) = 'object'::text) AND (runtime_owner ?& ARRAY['runtimeUrl'::text, 'applicationId'::text, 'applicationRevision'::text, 'tenantId'::text, 'projectId'::text]) AND ((runtime_owner - ARRAY['runtimeUrl'::text, 'applicationId'::text, 'applicationRevision'::text, 'tenantId'::text, 'projectId'::text]) = '{}'::jsonb) AND (jsonb_typeof((runtime_owner -> 'runtimeUrl'::text)) = 'string'::text) AND ((length((runtime_owner ->> 'runtimeUrl'::text)) >= 1) AND (length((runtime_owner ->> 'runtimeUrl'::text)) <= 2048)) AND (jsonb_typeof((runtime_owner -> 'applicationId'::text)) = 'string'::text) AND ((length((runtime_owner ->> 'applicationId'::text)) >= 1) AND (length((runtime_owner ->> 'applicationId'::text)) <= 128)) AND (jsonb_typeof((runtime_owner -> 'applicationRevision'::text)) = 'string'::text) AND ((length((runtime_owner ->> 'applicationRevision'::text)) >= 1) AND (length((runtime_owner ->> 'applicationRevision'::text)) <= 512)) AND (jsonb_typeof((runtime_owner -> 'tenantId'::text)) = 'string'::text) AND ((length((runtime_owner ->> 'tenantId'::text)) >= 1) AND (length((runtime_owner ->> 'tenantId'::text)) <= 256)) AND (jsonb_typeof((runtime_owner -> 'projectId'::text)) = 'string'::text) AND ((length((runtime_owner ->> 'projectId'::text)) >= 1) AND (length((runtime_owner ->> 'projectId'::text)) <= 256))) IS TRUE))
);
ALTER TABLE ONLY public.intelligence_organization_outbound_connections ALTER COLUMN id SET (pg_attver=47332360);
ALTER TABLE ONLY public.intelligence_organization_outbound_connections ALTER COLUMN org_id SET (pg_attver=47332360);
ALTER TABLE ONLY public.intelligence_organization_outbound_connections ALTER COLUMN initial_binding_id SET (pg_attver=47332360);
ALTER TABLE ONLY public.intelligence_organization_outbound_connections ALTER COLUMN provider_id SET (pg_attver=47332360);
ALTER TABLE ONLY public.intelligence_organization_outbound_connections ALTER COLUMN provider SET (pg_attver=47332360);
ALTER TABLE ONLY public.intelligence_organization_outbound_connections ALTER COLUMN provider_hash SET (pg_attver=47332360);
ALTER TABLE ONLY public.intelligence_organization_outbound_connections ALTER COLUMN source_id SET (pg_attver=47332360);
ALTER TABLE ONLY public.intelligence_organization_outbound_connections ALTER COLUMN actor_ids SET (pg_attver=47332360);
ALTER TABLE ONLY public.intelligence_organization_outbound_connections ALTER COLUMN audience SET (pg_attver=47332360);
ALTER TABLE ONLY public.intelligence_organization_outbound_connections ALTER COLUMN policy_revision SET (pg_attver=47332360);
ALTER TABLE ONLY public.intelligence_organization_outbound_connections ALTER COLUMN runtime_owner SET (pg_attver=47332360);
ALTER TABLE ONLY public.intelligence_organization_outbound_connections ALTER COLUMN requested_by SET (pg_attver=47332360);
ALTER TABLE ONLY public.intelligence_organization_outbound_connections ALTER COLUMN authorized_by SET (pg_attver=47332360);
ALTER TABLE ONLY public.intelligence_organization_outbound_connections ALTER COLUMN state SET (pg_attver=47332360);
ALTER TABLE ONLY public.intelligence_organization_outbound_connections ALTER COLUMN expires_at SET (pg_attver=47332360);
ALTER TABLE ONLY public.intelligence_organization_outbound_connections ALTER COLUMN created_at SET (pg_attver=47332360);
ALTER TABLE ONLY public.intelligence_organization_outbound_connections ALTER COLUMN responded_at SET (pg_attver=47332360);
ALTER TABLE ONLY public.intelligence_organization_outbound_connections ALTER COLUMN revoked_at SET (pg_attver=47332360);

--
-- Name: intelligence_outbound_connections; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.intelligence_outbound_connections (
    id uuid NOT NULL,
    org_id uuid NOT NULL,
    conversation_id uuid NOT NULL,
    session_id text NOT NULL,
    owner_id uuid,
    actor_id uuid NOT NULL,
    target_id uuid NOT NULL,
    target_version bigint NOT NULL,
    execution_context jsonb NOT NULL,
    source_snapshot jsonb NOT NULL,
    provider_id text NOT NULL,
    provider jsonb NOT NULL,
    provider_hash text NOT NULL,
    operation_id text NOT NULL,
    request_hash text NOT NULL,
    state text DEFAULT 'pending'::text NOT NULL,
    attempt_id text,
    authorization_url text,
    callback_url text,
    decline_delivered_at timestamp with time zone,
    callback_digest text,
    response_operation_id text,
    native_event_id text,
    responded_at timestamp with time zone,
    verified_at timestamp with time zone,
    last_content_digest text,
    revoked_at timestamp with time zone,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    expires_at timestamp with time zone DEFAULT (now() + '01:00:00'::interval) NOT NULL,
    ownership text DEFAULT 'personal'::text NOT NULL,
    organization_connection_id uuid,
    CONSTRAINT intelligence_outbound_connections_attempt_id_check CHECK (((length(attempt_id) >= 1) AND (length(attempt_id) <= 256))),
    CONSTRAINT intelligence_outbound_connections_authorization_url_check CHECK (((length(authorization_url) >= 1) AND (length(authorization_url) <= 4096))),
    CONSTRAINT intelligence_outbound_connections_callback_digest_check CHECK ((length(callback_digest) = 64)),
    CONSTRAINT intelligence_outbound_connections_callback_url_check CHECK (((length(callback_url) >= 1) AND (length(callback_url) <= 4096))),
    CONSTRAINT intelligence_outbound_connections_check CHECK ((((attempt_id IS NULL) AND (authorization_url IS NULL) AND (callback_digest IS NULL) AND (callback_url IS NULL)) OR ((attempt_id IS NOT NULL) AND (authorization_url IS NOT NULL) AND (callback_digest IS NOT NULL) AND (callback_url IS NOT NULL)))),
    CONSTRAINT intelligence_outbound_connections_check1 CHECK ((((response_operation_id IS NULL) AND (responded_at IS NULL) AND (native_event_id IS NULL)) OR ((response_operation_id IS NOT NULL) AND (responded_at IS NOT NULL) AND (native_event_id IS NOT NULL)))),
    CONSTRAINT intelligence_outbound_connections_check4 CHECK (((state <> 'revoked'::text) OR (revoked_at IS NOT NULL))),
    CONSTRAINT intelligence_outbound_connections_execution_context_check CHECK ((jsonb_typeof(execution_context) = 'object'::text)),
    CONSTRAINT intelligence_outbound_connections_last_content_digest_check CHECK ((length(last_content_digest) = 64)),
    CONSTRAINT intelligence_outbound_connections_native_event_id_check CHECK (((length(native_event_id) >= 1) AND (length(native_event_id) <= 256))),
    CONSTRAINT intelligence_outbound_connections_operation_id_check CHECK ((operation_id ~ '^[A-Za-z0-9:_.-]{1,128}$'::text)),
    CONSTRAINT intelligence_outbound_connections_provider_check CHECK ((jsonb_typeof(provider) = 'object'::text)),
    CONSTRAINT intelligence_outbound_connections_provider_hash_check CHECK ((length(provider_hash) = 64)),
    CONSTRAINT intelligence_outbound_connections_provider_id_check CHECK (((length(provider_id) >= 1) AND (length(provider_id) <= 64))),
    CONSTRAINT intelligence_outbound_connections_request_hash_check CHECK ((length(request_hash) = 64)),
    CONSTRAINT intelligence_outbound_connections_response_operation_id_check CHECK ((response_operation_id ~ '^[A-Za-z0-9:_.-]{1,128}$'::text)),
    CONSTRAINT intelligence_outbound_connections_session_id_check CHECK (((length(session_id) >= 1) AND (length(session_id) <= 256))),
    CONSTRAINT intelligence_outbound_connections_source_snapshot_check CHECK ((jsonb_typeof(source_snapshot) = 'array'::text)),
    CONSTRAINT intelligence_outbound_connections_state_check CHECK ((state = ANY (ARRAY['pending'::text, 'approved'::text, 'denied'::text, 'revoked'::text]))),
    CONSTRAINT outbound_human_approval CHECK (((state <> ALL (ARRAY['approved'::text, 'denied'::text])) OR (response_operation_id IS NOT NULL) OR ((ownership = 'organization'::text) AND (organization_connection_id IS NOT NULL)))),
    CONSTRAINT outbound_owner_kind CHECK ((((ownership = 'personal'::text) AND (owner_id IS NOT NULL) AND (organization_connection_id IS NULL)) OR ((ownership = 'organization'::text) AND (owner_id IS NULL) AND (organization_connection_id IS NOT NULL)))),
    CONSTRAINT outbound_verified_receipt CHECK (((verified_at IS NULL) OR ((last_content_digest IS NOT NULL) AND ((response_operation_id IS NOT NULL) OR ((ownership = 'organization'::text) AND (organization_connection_id IS NOT NULL))))))
);
ALTER TABLE ONLY public.intelligence_outbound_connections ALTER COLUMN id SET (pg_attver=47241400);
ALTER TABLE ONLY public.intelligence_outbound_connections ALTER COLUMN org_id SET (pg_attver=47241400);
ALTER TABLE ONLY public.intelligence_outbound_connections ALTER COLUMN conversation_id SET (pg_attver=47241400);
ALTER TABLE ONLY public.intelligence_outbound_connections ALTER COLUMN session_id SET (pg_attver=47241400);
ALTER TABLE ONLY public.intelligence_outbound_connections ALTER COLUMN owner_id SET (pg_attver=47241400);
ALTER TABLE ONLY public.intelligence_outbound_connections ALTER COLUMN actor_id SET (pg_attver=47241400);
ALTER TABLE ONLY public.intelligence_outbound_connections ALTER COLUMN target_id SET (pg_attver=47241400);
ALTER TABLE ONLY public.intelligence_outbound_connections ALTER COLUMN target_version SET (pg_attver=47241400);
ALTER TABLE ONLY public.intelligence_outbound_connections ALTER COLUMN execution_context SET (pg_attver=47241400);
ALTER TABLE ONLY public.intelligence_outbound_connections ALTER COLUMN source_snapshot SET (pg_attver=47241400);
ALTER TABLE ONLY public.intelligence_outbound_connections ALTER COLUMN provider_id SET (pg_attver=47241400);
ALTER TABLE ONLY public.intelligence_outbound_connections ALTER COLUMN provider SET (pg_attver=47241400);
ALTER TABLE ONLY public.intelligence_outbound_connections ALTER COLUMN provider_hash SET (pg_attver=47241400);
ALTER TABLE ONLY public.intelligence_outbound_connections ALTER COLUMN operation_id SET (pg_attver=47241400);
ALTER TABLE ONLY public.intelligence_outbound_connections ALTER COLUMN request_hash SET (pg_attver=47241400);
ALTER TABLE ONLY public.intelligence_outbound_connections ALTER COLUMN state SET (pg_attver=47241400);
ALTER TABLE ONLY public.intelligence_outbound_connections ALTER COLUMN attempt_id SET (pg_attver=47241400);
ALTER TABLE ONLY public.intelligence_outbound_connections ALTER COLUMN authorization_url SET (pg_attver=47241400);
ALTER TABLE ONLY public.intelligence_outbound_connections ALTER COLUMN callback_url SET (pg_attver=47241400);
ALTER TABLE ONLY public.intelligence_outbound_connections ALTER COLUMN decline_delivered_at SET (pg_attver=47241400);
ALTER TABLE ONLY public.intelligence_outbound_connections ALTER COLUMN callback_digest SET (pg_attver=47241400);
ALTER TABLE ONLY public.intelligence_outbound_connections ALTER COLUMN response_operation_id SET (pg_attver=47241400);
ALTER TABLE ONLY public.intelligence_outbound_connections ALTER COLUMN native_event_id SET (pg_attver=47241400);
ALTER TABLE ONLY public.intelligence_outbound_connections ALTER COLUMN responded_at SET (pg_attver=47241400);
ALTER TABLE ONLY public.intelligence_outbound_connections ALTER COLUMN verified_at SET (pg_attver=47241400);
ALTER TABLE ONLY public.intelligence_outbound_connections ALTER COLUMN last_content_digest SET (pg_attver=47241400);
ALTER TABLE ONLY public.intelligence_outbound_connections ALTER COLUMN revoked_at SET (pg_attver=47241400);
ALTER TABLE ONLY public.intelligence_outbound_connections ALTER COLUMN created_at SET (pg_attver=47241400);
ALTER TABLE ONLY public.intelligence_outbound_connections ALTER COLUMN expires_at SET (pg_attver=47241400);
ALTER TABLE ONLY public.intelligence_outbound_connections ALTER COLUMN ownership SET (pg_attver=47241400);
ALTER TABLE ONLY public.intelligence_outbound_connections ALTER COLUMN organization_connection_id SET (pg_attver=47241400);

--
-- Name: intelligence_records; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.intelligence_records (
    resource_id uuid NOT NULL,
    title text NOT NULL,
    body text NOT NULL,
    source_resource_id uuid,
    source_version bigint,
    supersedes_id uuid,
    tombstoned_at timestamp with time zone,
    search tsvector GENERATED ALWAYS AS (to_tsvector('english'::regconfig, ((title || ' '::text) || body))) STORED,
    CONSTRAINT intelligence_records_body_check CHECK ((length(body) <= 32000)),
    CONSTRAINT intelligence_records_check CHECK (((source_resource_id IS NULL) = (source_version IS NULL))),
    CONSTRAINT intelligence_records_title_check CHECK (((length(title) >= 1) AND (length(title) <= 240)))
);
ALTER TABLE ONLY public.intelligence_records ALTER COLUMN resource_id SET (pg_attver=46529136);
ALTER TABLE ONLY public.intelligence_records ALTER COLUMN title SET (pg_attver=46529136);
ALTER TABLE ONLY public.intelligence_records ALTER COLUMN body SET (pg_attver=46529136);
ALTER TABLE ONLY public.intelligence_records ALTER COLUMN source_resource_id SET (pg_attver=46529136);
ALTER TABLE ONLY public.intelligence_records ALTER COLUMN source_version SET (pg_attver=46529136);
ALTER TABLE ONLY public.intelligence_records ALTER COLUMN supersedes_id SET (pg_attver=46529136);
ALTER TABLE ONLY public.intelligence_records ALTER COLUMN tombstoned_at SET (pg_attver=46529136);
ALTER TABLE ONLY public.intelligence_records ALTER COLUMN search SET (pg_attver=46529136);

--
-- Name: intelligence_repository_sources; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.intelligence_repository_sources (
    conversation_id uuid NOT NULL,
    repository_id text NOT NULL,
    provider text NOT NULL,
    access_project_id uuid NOT NULL,
    CONSTRAINT intelligence_repository_sources_provider_check CHECK ((provider = ANY (ARRAY['github'::text, 'our_git'::text])))
);
ALTER TABLE ONLY public.intelligence_repository_sources ALTER COLUMN conversation_id SET (pg_attver=51838656);
ALTER TABLE ONLY public.intelligence_repository_sources ALTER COLUMN repository_id SET (pg_attver=51838656);
ALTER TABLE ONLY public.intelligence_repository_sources ALTER COLUMN provider SET (pg_attver=51838656);
ALTER TABLE ONLY public.intelligence_repository_sources ALTER COLUMN access_project_id SET (pg_attver=51838656);

--
-- Name: intelligence_skill_revisions; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.intelligence_skill_revisions (
    skill_id uuid NOT NULL,
    revision bigint NOT NULL,
    title text NOT NULL,
    description text NOT NULL,
    markdown text NOT NULL,
    roles text[] NOT NULL,
    enabled boolean DEFAULT false NOT NULL,
    source_refs jsonb DEFAULT '[]'::jsonb NOT NULL,
    source_policy_revision bigint NOT NULL,
    authored_by uuid NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT intelligence_skill_revisions_description_check CHECK (((length(description) >= 1) AND (length(description) <= 1000))),
    CONSTRAINT intelligence_skill_revisions_markdown_check CHECK (((length(markdown) >= 1) AND (length(markdown) <= 32000))),
    CONSTRAINT intelligence_skill_revisions_revision_check CHECK ((revision > 0)),
    CONSTRAINT intelligence_skill_revisions_roles_check CHECK (((cardinality(roles) >= 1) AND (cardinality(roles) <= 7) AND (roles <@ ARRAY['chief'::text, 'researcher'::text, 'product-author'::text, 'architect'::text, 'planner'::text, 'delivery-steward'::text, 'knowledge-curator'::text]))),
    CONSTRAINT intelligence_skill_revisions_source_refs_check CHECK (((jsonb_typeof(source_refs) = 'array'::text) AND (jsonb_array_length(source_refs) <= 250))),
    CONSTRAINT intelligence_skill_revisions_title_check CHECK (((length(title) >= 1) AND (length(title) <= 240)))
);
ALTER TABLE ONLY public.intelligence_skill_revisions ALTER COLUMN skill_id SET (pg_attver=46992952);
ALTER TABLE ONLY public.intelligence_skill_revisions ALTER COLUMN revision SET (pg_attver=46992952);
ALTER TABLE ONLY public.intelligence_skill_revisions ALTER COLUMN title SET (pg_attver=46992952);
ALTER TABLE ONLY public.intelligence_skill_revisions ALTER COLUMN description SET (pg_attver=46992952);
ALTER TABLE ONLY public.intelligence_skill_revisions ALTER COLUMN markdown SET (pg_attver=46992952);
ALTER TABLE ONLY public.intelligence_skill_revisions ALTER COLUMN roles SET (pg_attver=46992952);
ALTER TABLE ONLY public.intelligence_skill_revisions ALTER COLUMN enabled SET (pg_attver=46992952);
ALTER TABLE ONLY public.intelligence_skill_revisions ALTER COLUMN source_refs SET (pg_attver=46992952);
ALTER TABLE ONLY public.intelligence_skill_revisions ALTER COLUMN source_policy_revision SET (pg_attver=46992952);
ALTER TABLE ONLY public.intelligence_skill_revisions ALTER COLUMN authored_by SET (pg_attver=46992952);
ALTER TABLE ONLY public.intelligence_skill_revisions ALTER COLUMN created_at SET (pg_attver=46992952);

--
-- Name: intelligence_skills; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.intelligence_skills (
    resource_id uuid NOT NULL,
    org_id uuid NOT NULL,
    name text NOT NULL,
    current_revision bigint DEFAULT 1 NOT NULL,
    disabled_at timestamp with time zone,
    CONSTRAINT intelligence_skills_current_revision_check CHECK ((current_revision > 0)),
    CONSTRAINT intelligence_skills_name_check CHECK ((name ~ '^[a-z][a-z0-9-]{1,63}$'::text))
);
ALTER TABLE ONLY public.intelligence_skills ALTER COLUMN resource_id SET (pg_attver=46972504);
ALTER TABLE ONLY public.intelligence_skills ALTER COLUMN org_id SET (pg_attver=46972504);
ALTER TABLE ONLY public.intelligence_skills ALTER COLUMN name SET (pg_attver=46972504);
ALTER TABLE ONLY public.intelligence_skills ALTER COLUMN current_revision SET (pg_attver=46972504);
ALTER TABLE ONLY public.intelligence_skills ALTER COLUMN disabled_at SET (pg_attver=46972504);

--
-- Name: intelligence_specialists; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.intelligence_specialists (
    org_id uuid NOT NULL,
    conversation_id uuid NOT NULL,
    session_id text NOT NULL,
    root_session_id text NOT NULL,
    parent_call_id text NOT NULL,
    specialist text NOT NULL,
    state text DEFAULT 'active'::text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT intelligence_specialists_state_check CHECK ((state = ANY (ARRAY['active'::text, 'cancelled'::text, 'retired'::text])))
);
ALTER TABLE ONLY public.intelligence_specialists ALTER COLUMN org_id SET (pg_attver=46929000);
ALTER TABLE ONLY public.intelligence_specialists ALTER COLUMN conversation_id SET (pg_attver=46929000);
ALTER TABLE ONLY public.intelligence_specialists ALTER COLUMN session_id SET (pg_attver=46929000);
ALTER TABLE ONLY public.intelligence_specialists ALTER COLUMN root_session_id SET (pg_attver=46929000);
ALTER TABLE ONLY public.intelligence_specialists ALTER COLUMN parent_call_id SET (pg_attver=46929000);
ALTER TABLE ONLY public.intelligence_specialists ALTER COLUMN specialist SET (pg_attver=46929000);
ALTER TABLE ONLY public.intelligence_specialists ALTER COLUMN state SET (pg_attver=46929000);
ALTER TABLE ONLY public.intelligence_specialists ALTER COLUMN created_at SET (pg_attver=46929000);

--
-- Name: knowledge_draft_checkpoints; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.knowledge_draft_checkpoints (
    id uuid NOT NULL,
    project_id uuid NOT NULL,
    conversation_id uuid NOT NULL,
    actor_id uuid NOT NULL,
    operation_id text NOT NULL,
    request_sha256 text NOT NULL,
    base_revision uuid,
    manifest jsonb NOT NULL,
    file_count integer NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY public.knowledge_draft_checkpoints ALTER COLUMN id SET (pg_attver=47618888);
ALTER TABLE ONLY public.knowledge_draft_checkpoints ALTER COLUMN project_id SET (pg_attver=47618888);
ALTER TABLE ONLY public.knowledge_draft_checkpoints ALTER COLUMN conversation_id SET (pg_attver=47618888);
ALTER TABLE ONLY public.knowledge_draft_checkpoints ALTER COLUMN actor_id SET (pg_attver=47618888);
ALTER TABLE ONLY public.knowledge_draft_checkpoints ALTER COLUMN operation_id SET (pg_attver=47618888);
ALTER TABLE ONLY public.knowledge_draft_checkpoints ALTER COLUMN request_sha256 SET (pg_attver=47618888);
ALTER TABLE ONLY public.knowledge_draft_checkpoints ALTER COLUMN base_revision SET (pg_attver=47618888);
ALTER TABLE ONLY public.knowledge_draft_checkpoints ALTER COLUMN manifest SET (pg_attver=47618888);
ALTER TABLE ONLY public.knowledge_draft_checkpoints ALTER COLUMN file_count SET (pg_attver=47618888);
ALTER TABLE ONLY public.knowledge_draft_checkpoints ALTER COLUMN created_at SET (pg_attver=47618888);

--
-- Name: knowledge_file_acceptances; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.knowledge_file_acceptances (
    id uuid NOT NULL,
    project_id uuid NOT NULL,
    thread_id uuid,
    file_id uuid NOT NULL,
    revision uuid NOT NULL,
    previous_revision uuid,
    applicability text NOT NULL,
    actor_id uuid NOT NULL,
    operation_id text NOT NULL,
    accepted_at timestamp with time zone DEFAULT now() NOT NULL,
    action text DEFAULT 'accept'::text NOT NULL,
    result_revision uuid,
    rationale text DEFAULT ''::text NOT NULL,
    superseded jsonb DEFAULT '[]'::jsonb NOT NULL,
    channel text
);
ALTER TABLE ONLY public.knowledge_file_acceptances ALTER COLUMN id SET (pg_attver=47570384);
ALTER TABLE ONLY public.knowledge_file_acceptances ALTER COLUMN project_id SET (pg_attver=47570384);
ALTER TABLE ONLY public.knowledge_file_acceptances ALTER COLUMN thread_id SET (pg_attver=47570384);
ALTER TABLE ONLY public.knowledge_file_acceptances ALTER COLUMN file_id SET (pg_attver=47570384);
ALTER TABLE ONLY public.knowledge_file_acceptances ALTER COLUMN revision SET (pg_attver=47570384);
ALTER TABLE ONLY public.knowledge_file_acceptances ALTER COLUMN previous_revision SET (pg_attver=47570384);
ALTER TABLE ONLY public.knowledge_file_acceptances ALTER COLUMN applicability SET (pg_attver=47570384);
ALTER TABLE ONLY public.knowledge_file_acceptances ALTER COLUMN actor_id SET (pg_attver=47570384);
ALTER TABLE ONLY public.knowledge_file_acceptances ALTER COLUMN operation_id SET (pg_attver=47570384);
ALTER TABLE ONLY public.knowledge_file_acceptances ALTER COLUMN accepted_at SET (pg_attver=47570384);
ALTER TABLE ONLY public.knowledge_file_acceptances ALTER COLUMN action SET (pg_attver=47570384);
ALTER TABLE ONLY public.knowledge_file_acceptances ALTER COLUMN result_revision SET (pg_attver=47570384);
ALTER TABLE ONLY public.knowledge_file_acceptances ALTER COLUMN rationale SET (pg_attver=47570384);
ALTER TABLE ONLY public.knowledge_file_acceptances ALTER COLUMN superseded SET (pg_attver=47570384);
ALTER TABLE ONLY public.knowledge_file_acceptances ALTER COLUMN channel SET (pg_attver=51351776);

--
-- Name: knowledge_file_heads; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.knowledge_file_heads (
    project_id uuid NOT NULL,
    revision uuid
);
ALTER TABLE ONLY public.knowledge_file_heads ALTER COLUMN project_id SET (pg_attver=47544088);
ALTER TABLE ONLY public.knowledge_file_heads ALTER COLUMN revision SET (pg_attver=47544088);

--
-- Name: knowledge_file_proposals; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.knowledge_file_proposals (
    thread_id uuid NOT NULL,
    file_id uuid NOT NULL,
    revision uuid NOT NULL,
    project_id uuid NOT NULL,
    expected_accepted_revision uuid,
    applicability text DEFAULT ''::text NOT NULL
);
ALTER TABLE ONLY public.knowledge_file_proposals ALTER COLUMN thread_id SET (pg_attver=47603056);
ALTER TABLE ONLY public.knowledge_file_proposals ALTER COLUMN file_id SET (pg_attver=47603056);
ALTER TABLE ONLY public.knowledge_file_proposals ALTER COLUMN revision SET (pg_attver=47603056);
ALTER TABLE ONLY public.knowledge_file_proposals ALTER COLUMN project_id SET (pg_attver=47603056);
ALTER TABLE ONLY public.knowledge_file_proposals ALTER COLUMN expected_accepted_revision SET (pg_attver=47603056);
ALTER TABLE ONLY public.knowledge_file_proposals ALTER COLUMN applicability SET (pg_attver=47603056);

--
-- Name: knowledge_file_publications; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.knowledge_file_publications (
    project_id uuid NOT NULL,
    revision uuid NOT NULL,
    parent_revision uuid,
    actor_id uuid NOT NULL,
    operation_id text NOT NULL,
    request_sha256 text NOT NULL,
    manifest_ref jsonb NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY public.knowledge_file_publications ALTER COLUMN project_id SET (pg_attver=47551104);
ALTER TABLE ONLY public.knowledge_file_publications ALTER COLUMN revision SET (pg_attver=47551104);
ALTER TABLE ONLY public.knowledge_file_publications ALTER COLUMN parent_revision SET (pg_attver=47551104);
ALTER TABLE ONLY public.knowledge_file_publications ALTER COLUMN actor_id SET (pg_attver=47551104);
ALTER TABLE ONLY public.knowledge_file_publications ALTER COLUMN operation_id SET (pg_attver=47551104);
ALTER TABLE ONLY public.knowledge_file_publications ALTER COLUMN request_sha256 SET (pg_attver=47551104);
ALTER TABLE ONLY public.knowledge_file_publications ALTER COLUMN manifest_ref SET (pg_attver=47551104);
ALTER TABLE ONLY public.knowledge_file_publications ALTER COLUMN created_at SET (pg_attver=47551104);

--
-- Name: knowledge_maintenance_projects; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.knowledge_maintenance_projects (
    project_id uuid NOT NULL,
    granted_by uuid NOT NULL,
    enabled boolean NOT NULL,
    comparisons bigint NOT NULL,
    next_review timestamp with time zone DEFAULT now() NOT NULL,
    cursor_id uuid,
    model_calls bigint DEFAULT 0 NOT NULL,
    last_review timestamp with time zone,
    CONSTRAINT knowledge_maintenance_projects_comparisons_check CHECK (((comparisons >= 1) AND (comparisons <= 12)))
);
ALTER TABLE ONLY public.knowledge_maintenance_projects ALTER COLUMN project_id SET (pg_attver=55245120);
ALTER TABLE ONLY public.knowledge_maintenance_projects ALTER COLUMN granted_by SET (pg_attver=55245120);
ALTER TABLE ONLY public.knowledge_maintenance_projects ALTER COLUMN enabled SET (pg_attver=55245120);
ALTER TABLE ONLY public.knowledge_maintenance_projects ALTER COLUMN comparisons SET (pg_attver=55245120);
ALTER TABLE ONLY public.knowledge_maintenance_projects ALTER COLUMN next_review SET (pg_attver=55245120);
ALTER TABLE ONLY public.knowledge_maintenance_projects ALTER COLUMN cursor_id SET (pg_attver=55245120);
ALTER TABLE ONLY public.knowledge_maintenance_projects ALTER COLUMN model_calls SET (pg_attver=55245120);
ALTER TABLE ONLY public.knowledge_maintenance_projects ALTER COLUMN last_review SET (pg_attver=55245120);

--
-- Name: knowledge_maintenance_reviews; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.knowledge_maintenance_reviews (
    id uuid NOT NULL,
    project_id uuid NOT NULL,
    survivor uuid NOT NULL,
    other_id uuid NOT NULL,
    fingerprint text NOT NULL,
    reviewed_revision uuid NOT NULL,
    result_revision uuid,
    undone_revision uuid,
    reason text NOT NULL,
    model_used boolean NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    run_id uuid,
    action text
);
ALTER TABLE ONLY public.knowledge_maintenance_reviews ALTER COLUMN id SET (pg_attver=55267664);
ALTER TABLE ONLY public.knowledge_maintenance_reviews ALTER COLUMN project_id SET (pg_attver=55267664);
ALTER TABLE ONLY public.knowledge_maintenance_reviews ALTER COLUMN survivor SET (pg_attver=55267664);
ALTER TABLE ONLY public.knowledge_maintenance_reviews ALTER COLUMN other_id SET (pg_attver=55267664);
ALTER TABLE ONLY public.knowledge_maintenance_reviews ALTER COLUMN fingerprint SET (pg_attver=55267664);
ALTER TABLE ONLY public.knowledge_maintenance_reviews ALTER COLUMN reviewed_revision SET (pg_attver=55267664);
ALTER TABLE ONLY public.knowledge_maintenance_reviews ALTER COLUMN result_revision SET (pg_attver=55267664);
ALTER TABLE ONLY public.knowledge_maintenance_reviews ALTER COLUMN undone_revision SET (pg_attver=55267664);
ALTER TABLE ONLY public.knowledge_maintenance_reviews ALTER COLUMN reason SET (pg_attver=55267664);
ALTER TABLE ONLY public.knowledge_maintenance_reviews ALTER COLUMN model_used SET (pg_attver=55267664);
ALTER TABLE ONLY public.knowledge_maintenance_reviews ALTER COLUMN created_at SET (pg_attver=55267664);
ALTER TABLE ONLY public.knowledge_maintenance_reviews ALTER COLUMN run_id SET (pg_attver=55421312);
ALTER TABLE ONLY public.knowledge_maintenance_reviews ALTER COLUMN action SET (pg_attver=55422176);

--
-- Name: knowledge_maintenance_runs; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.knowledge_maintenance_runs (
    id uuid NOT NULL,
    project_id uuid NOT NULL,
    state text NOT NULL,
    trigger text NOT NULL,
    requested_by uuid,
    started_at timestamp with time zone DEFAULT now() NOT NULL,
    finished_at timestamp with time zone,
    compared bigint DEFAULT 0 NOT NULL,
    repaired bigint DEFAULT 0 NOT NULL,
    model_calls bigint DEFAULT 0 NOT NULL,
    error text,
    conversation_id uuid,
    review_revision uuid,
    review_documents uuid[],
    next_cursor uuid,
    submitted_at timestamp with time zone,
    CONSTRAINT knowledge_maintenance_runs_state_check CHECK ((state = ANY (ARRAY['queued'::text, 'running'::text, 'completed'::text, 'failed'::text]))),
    CONSTRAINT knowledge_maintenance_runs_trigger_check CHECK ((trigger = ANY (ARRAY['scheduled'::text, 'manual'::text])))
);
ALTER TABLE ONLY public.knowledge_maintenance_runs ALTER COLUMN id SET (pg_attver=55332080);
ALTER TABLE ONLY public.knowledge_maintenance_runs ALTER COLUMN project_id SET (pg_attver=55332080);
ALTER TABLE ONLY public.knowledge_maintenance_runs ALTER COLUMN state SET (pg_attver=55332080);
ALTER TABLE ONLY public.knowledge_maintenance_runs ALTER COLUMN trigger SET (pg_attver=55332080);
ALTER TABLE ONLY public.knowledge_maintenance_runs ALTER COLUMN requested_by SET (pg_attver=55332080);
ALTER TABLE ONLY public.knowledge_maintenance_runs ALTER COLUMN started_at SET (pg_attver=55332080);
ALTER TABLE ONLY public.knowledge_maintenance_runs ALTER COLUMN finished_at SET (pg_attver=55332080);
ALTER TABLE ONLY public.knowledge_maintenance_runs ALTER COLUMN compared SET (pg_attver=55332080);
ALTER TABLE ONLY public.knowledge_maintenance_runs ALTER COLUMN repaired SET (pg_attver=55332080);
ALTER TABLE ONLY public.knowledge_maintenance_runs ALTER COLUMN model_calls SET (pg_attver=55332080);
ALTER TABLE ONLY public.knowledge_maintenance_runs ALTER COLUMN error SET (pg_attver=55332080);
ALTER TABLE ONLY public.knowledge_maintenance_runs ALTER COLUMN conversation_id SET (pg_attver=55418528);
ALTER TABLE ONLY public.knowledge_maintenance_runs ALTER COLUMN review_revision SET (pg_attver=55419000);
ALTER TABLE ONLY public.knowledge_maintenance_runs ALTER COLUMN review_documents SET (pg_attver=55419448);
ALTER TABLE ONLY public.knowledge_maintenance_runs ALTER COLUMN next_cursor SET (pg_attver=55419896);
ALTER TABLE ONLY public.knowledge_maintenance_runs ALTER COLUMN submitted_at SET (pg_attver=55420752);

--
-- Name: local_auth_attempts; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.local_auth_attempts (
    username_hash text NOT NULL,
    attempts bigint DEFAULT 1 NOT NULL,
    window_start timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY public.local_auth_attempts ALTER COLUMN username_hash SET (pg_attver=49407600);
ALTER TABLE ONLY public.local_auth_attempts ALTER COLUMN attempts SET (pg_attver=49407600);
ALTER TABLE ONLY public.local_auth_attempts ALTER COLUMN window_start SET (pg_attver=49407600);

--
-- Name: local_auth_grants; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.local_auth_grants (
    user_id uuid NOT NULL,
    org_id uuid NOT NULL,
    active boolean DEFAULT true NOT NULL
);
ALTER TABLE ONLY public.local_auth_grants ALTER COLUMN user_id SET (pg_attver=49387192);
ALTER TABLE ONLY public.local_auth_grants ALTER COLUMN org_id SET (pg_attver=49387192);
ALTER TABLE ONLY public.local_auth_grants ALTER COLUMN active SET (pg_attver=49387192);

--
-- Name: local_credentials; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.local_credentials (
    user_id uuid NOT NULL,
    username text NOT NULL,
    password_hash text NOT NULL,
    active boolean DEFAULT true NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT local_credentials_username_check CHECK ((username ~ '^[a-z0-9][a-z0-9._-]{2,63}$'::text))
);
ALTER TABLE ONLY public.local_credentials ALTER COLUMN user_id SET (pg_attver=49363600);
ALTER TABLE ONLY public.local_credentials ALTER COLUMN username SET (pg_attver=49363600);
ALTER TABLE ONLY public.local_credentials ALTER COLUMN password_hash SET (pg_attver=49363600);
ALTER TABLE ONLY public.local_credentials ALTER COLUMN active SET (pg_attver=49363600);
ALTER TABLE ONLY public.local_credentials ALTER COLUMN created_at SET (pg_attver=49363600);

--
-- Name: managed_tenant_activity; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.managed_tenant_activity (
    tenant_id text NOT NULL,
    last_meaningful_activity_at timestamp with time zone,
    activity_sequence bigint DEFAULT 0 NOT NULL,
    mcp_calls bigint DEFAULT 0 NOT NULL,
    ui_actions bigint DEFAULT 0 NOT NULL,
    workspace_events bigint DEFAULT 0 NOT NULL,
    next_report_at timestamp with time zone DEFAULT now() NOT NULL,
    pending_report jsonb,
    urgent_report boolean DEFAULT false NOT NULL,
    delivery_lease_until timestamp with time zone,
    last_acknowledged_at timestamp with time zone,
    CONSTRAINT managed_tenant_activity_activity_sequence_check CHECK ((activity_sequence >= 0)),
    CONSTRAINT managed_tenant_activity_mcp_calls_check CHECK ((mcp_calls >= 0)),
    CONSTRAINT managed_tenant_activity_ui_actions_check CHECK ((ui_actions >= 0)),
    CONSTRAINT managed_tenant_activity_workspace_events_check CHECK ((workspace_events >= 0))
);
ALTER TABLE ONLY public.managed_tenant_activity ALTER COLUMN tenant_id SET (pg_attver=52004552);
ALTER TABLE ONLY public.managed_tenant_activity ALTER COLUMN last_meaningful_activity_at SET (pg_attver=52004552);
ALTER TABLE ONLY public.managed_tenant_activity ALTER COLUMN activity_sequence SET (pg_attver=52004552);
ALTER TABLE ONLY public.managed_tenant_activity ALTER COLUMN mcp_calls SET (pg_attver=52004552);
ALTER TABLE ONLY public.managed_tenant_activity ALTER COLUMN ui_actions SET (pg_attver=52004552);
ALTER TABLE ONLY public.managed_tenant_activity ALTER COLUMN workspace_events SET (pg_attver=52004552);
ALTER TABLE ONLY public.managed_tenant_activity ALTER COLUMN next_report_at SET (pg_attver=52004552);
ALTER TABLE ONLY public.managed_tenant_activity ALTER COLUMN pending_report SET (pg_attver=52004552);
ALTER TABLE ONLY public.managed_tenant_activity ALTER COLUMN urgent_report SET (pg_attver=52004552);
ALTER TABLE ONLY public.managed_tenant_activity ALTER COLUMN delivery_lease_until SET (pg_attver=52004552);
ALTER TABLE ONLY public.managed_tenant_activity ALTER COLUMN last_acknowledged_at SET (pg_attver=52004552);

--
-- Name: managed_tenant_activity_events; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.managed_tenant_activity_events (
    tenant_id text NOT NULL,
    event_key text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY public.managed_tenant_activity_events ALTER COLUMN tenant_id SET (pg_attver=52038352);
ALTER TABLE ONLY public.managed_tenant_activity_events ALTER COLUMN event_key SET (pg_attver=52038352);
ALTER TABLE ONLY public.managed_tenant_activity_events ALTER COLUMN created_at SET (pg_attver=52038352);

--
-- Name: mcp_card_approvals; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.mcp_card_approvals (
    approval_hash bytea NOT NULL,
    actor_id uuid NOT NULL,
    project_id uuid NOT NULL,
    action text NOT NULL,
    change_id text NOT NULL,
    head_sha text NOT NULL,
    expires_at timestamp with time zone NOT NULL,
    operation_id uuid
);
ALTER TABLE ONLY public.mcp_card_approvals ALTER COLUMN approval_hash SET (pg_attver=51608792);
ALTER TABLE ONLY public.mcp_card_approvals ALTER COLUMN actor_id SET (pg_attver=51608792);
ALTER TABLE ONLY public.mcp_card_approvals ALTER COLUMN project_id SET (pg_attver=51608792);
ALTER TABLE ONLY public.mcp_card_approvals ALTER COLUMN action SET (pg_attver=51608792);
ALTER TABLE ONLY public.mcp_card_approvals ALTER COLUMN change_id SET (pg_attver=51608792);
ALTER TABLE ONLY public.mcp_card_approvals ALTER COLUMN head_sha SET (pg_attver=51608792);
ALTER TABLE ONLY public.mcp_card_approvals ALTER COLUMN expires_at SET (pg_attver=51608792);
ALTER TABLE ONLY public.mcp_card_approvals ALTER COLUMN operation_id SET (pg_attver=51608792);

--
-- Name: mcp_event_observations; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.mcp_event_observations (
    subscription_id text NOT NULL,
    resource_id uuid NOT NULL,
    state_key text NOT NULL,
    revision bigint DEFAULT 1 NOT NULL,
    observed_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT mcp_event_observations_revision_check CHECK ((revision > 0))
);
ALTER TABLE ONLY public.mcp_event_observations ALTER COLUMN subscription_id SET (pg_attver=49918904);
ALTER TABLE ONLY public.mcp_event_observations ALTER COLUMN resource_id SET (pg_attver=49918904);
ALTER TABLE ONLY public.mcp_event_observations ALTER COLUMN state_key SET (pg_attver=49918904);
ALTER TABLE ONLY public.mcp_event_observations ALTER COLUMN revision SET (pg_attver=49918904);
ALTER TABLE ONLY public.mcp_event_observations ALTER COLUMN observed_at SET (pg_attver=49918904);

--
-- Name: mcp_event_subscriptions; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.mcp_event_subscriptions (
    id text NOT NULL,
    grant_id uuid NOT NULL,
    event text NOT NULL,
    arguments jsonb NOT NULL,
    url text NOT NULL,
    secret text NOT NULL,
    expires_at timestamp with time zone,
    observed_through timestamp with time zone DEFAULT now() NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    origin text DEFAULT 'client'::text NOT NULL,
    auth_header text,
    last_delivery_at timestamp with time zone,
    last_delivery_error text,
    previous_secret text,
    rotated_at timestamp with time zone,
    batch boolean DEFAULT true NOT NULL,
    secret_sealed text,
    previous_secret_sealed text,
    auth_header_sealed text,
    CONSTRAINT mcp_event_subscriptions_arguments_check CHECK ((jsonb_typeof(arguments) = 'object'::text)),
    CONSTRAINT mcp_event_subscriptions_id_check CHECK ((id ~ '^sub_[0-9a-f]{32}$'::text)),
    CONSTRAINT mcp_event_subscriptions_secret_check CHECK (((secret ~ '^whsec_'::text) AND (char_length(secret) <= 128))),
    CONSTRAINT mcp_event_subscriptions_url_check CHECK ((char_length(url) <= 2048))
);
ALTER TABLE ONLY public.mcp_event_subscriptions ALTER COLUMN id SET (pg_attver=49883176);
ALTER TABLE ONLY public.mcp_event_subscriptions ALTER COLUMN grant_id SET (pg_attver=49883176);
ALTER TABLE ONLY public.mcp_event_subscriptions ALTER COLUMN event SET (pg_attver=49883176);
ALTER TABLE ONLY public.mcp_event_subscriptions ALTER COLUMN arguments SET (pg_attver=49883176);
ALTER TABLE ONLY public.mcp_event_subscriptions ALTER COLUMN url SET (pg_attver=49883176);
ALTER TABLE ONLY public.mcp_event_subscriptions ALTER COLUMN secret SET (pg_attver=49883176);
ALTER TABLE ONLY public.mcp_event_subscriptions ALTER COLUMN expires_at SET (pg_attver=49883176);
ALTER TABLE ONLY public.mcp_event_subscriptions ALTER COLUMN observed_through SET (pg_attver=49883176);
ALTER TABLE ONLY public.mcp_event_subscriptions ALTER COLUMN created_at SET (pg_attver=49883176);
ALTER TABLE ONLY public.mcp_event_subscriptions ALTER COLUMN updated_at SET (pg_attver=49883176);
ALTER TABLE ONLY public.mcp_event_subscriptions ALTER COLUMN origin SET (pg_attver=50904032);
ALTER TABLE ONLY public.mcp_event_subscriptions ALTER COLUMN auth_header SET (pg_attver=50905408);
ALTER TABLE ONLY public.mcp_event_subscriptions ALTER COLUMN last_delivery_at SET (pg_attver=50910320);
ALTER TABLE ONLY public.mcp_event_subscriptions ALTER COLUMN last_delivery_error SET (pg_attver=50910768);
ALTER TABLE ONLY public.mcp_event_subscriptions ALTER COLUMN previous_secret SET (pg_attver=51500288);
ALTER TABLE ONLY public.mcp_event_subscriptions ALTER COLUMN rotated_at SET (pg_attver=51500736);
ALTER TABLE ONLY public.mcp_event_subscriptions ALTER COLUMN batch SET (pg_attver=54097576);
ALTER TABLE ONLY public.mcp_event_subscriptions ALTER COLUMN secret_sealed SET (pg_attver=54846944);
ALTER TABLE ONLY public.mcp_event_subscriptions ALTER COLUMN previous_secret_sealed SET (pg_attver=54847392);
ALTER TABLE ONLY public.mcp_event_subscriptions ALTER COLUMN auth_header_sealed SET (pg_attver=54847848);

--
-- Name: mcp_event_verifications; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.mcp_event_verifications (
    grant_id uuid NOT NULL,
    url text NOT NULL,
    secret_sha256 text NOT NULL,
    verified_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT mcp_event_verifications_secret_sha256_check CHECK ((secret_sha256 ~ '^[0-9a-f]{64}$'::text)),
    CONSTRAINT mcp_event_verifications_url_check CHECK ((char_length(url) <= 2048))
);
ALTER TABLE ONLY public.mcp_event_verifications ALTER COLUMN grant_id SET (pg_attver=51480240);
ALTER TABLE ONLY public.mcp_event_verifications ALTER COLUMN url SET (pg_attver=51480240);
ALTER TABLE ONLY public.mcp_event_verifications ALTER COLUMN secret_sha256 SET (pg_attver=51480240);
ALTER TABLE ONLY public.mcp_event_verifications ALTER COLUMN verified_at SET (pg_attver=51480240);

--
-- Name: mcp_feedback; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.mcp_feedback (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    org_id uuid NOT NULL,
    project_id uuid NOT NULL,
    actor_id uuid NOT NULL,
    grant_id uuid NOT NULL,
    client_id text NOT NULL,
    client_name text,
    client_version text,
    kind text NOT NULL,
    tool text,
    body text NOT NULL,
    expected text,
    error text,
    image_ref jsonb,
    image_type text,
    digest text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    about text DEFAULT 'tool'::text NOT NULL,
    CONSTRAINT mcp_feedback_about_check CHECK ((about = ANY (ARRAY['tool'::text, 'product'::text]))),
    CONSTRAINT mcp_feedback_body_check CHECK (((char_length(body) >= 1) AND (char_length(body) <= 4000))),
    CONSTRAINT mcp_feedback_check CHECK (((image_ref IS NULL) = (image_type IS NULL))),
    CONSTRAINT mcp_feedback_client_name_check CHECK ((char_length(client_name) <= 128)),
    CONSTRAINT mcp_feedback_client_version_check CHECK ((char_length(client_version) <= 128)),
    CONSTRAINT mcp_feedback_digest_check CHECK ((digest ~ '^[0-9a-f]{64}$'::text)),
    CONSTRAINT mcp_feedback_error_check CHECK ((char_length(error) <= 4000)),
    CONSTRAINT mcp_feedback_expected_check CHECK ((char_length(expected) <= 4000)),
    CONSTRAINT mcp_feedback_image_type_check CHECK ((image_type = ANY (ARRAY['image/png'::text, 'image/jpeg'::text, 'image/webp'::text, 'image/gif'::text]))),
    CONSTRAINT mcp_feedback_kind_check CHECK ((kind = ANY (ARRAY['broken'::text, 'confusing'::text, 'missing'::text, 'idea'::text]))),
    CONSTRAINT mcp_feedback_tool_check CHECK ((char_length(tool) <= 200))
);
ALTER TABLE ONLY public.mcp_feedback ALTER COLUMN id SET (pg_attver=51511040);
ALTER TABLE ONLY public.mcp_feedback ALTER COLUMN org_id SET (pg_attver=51511040);
ALTER TABLE ONLY public.mcp_feedback ALTER COLUMN project_id SET (pg_attver=51511040);
ALTER TABLE ONLY public.mcp_feedback ALTER COLUMN actor_id SET (pg_attver=51511040);
ALTER TABLE ONLY public.mcp_feedback ALTER COLUMN grant_id SET (pg_attver=51511040);
ALTER TABLE ONLY public.mcp_feedback ALTER COLUMN client_id SET (pg_attver=51511040);
ALTER TABLE ONLY public.mcp_feedback ALTER COLUMN client_name SET (pg_attver=51511040);
ALTER TABLE ONLY public.mcp_feedback ALTER COLUMN client_version SET (pg_attver=51511040);
ALTER TABLE ONLY public.mcp_feedback ALTER COLUMN kind SET (pg_attver=51511040);
ALTER TABLE ONLY public.mcp_feedback ALTER COLUMN tool SET (pg_attver=51511040);
ALTER TABLE ONLY public.mcp_feedback ALTER COLUMN body SET (pg_attver=51511040);
ALTER TABLE ONLY public.mcp_feedback ALTER COLUMN expected SET (pg_attver=51511040);
ALTER TABLE ONLY public.mcp_feedback ALTER COLUMN error SET (pg_attver=51511040);
ALTER TABLE ONLY public.mcp_feedback ALTER COLUMN image_ref SET (pg_attver=51511040);
ALTER TABLE ONLY public.mcp_feedback ALTER COLUMN image_type SET (pg_attver=51511040);
ALTER TABLE ONLY public.mcp_feedback ALTER COLUMN digest SET (pg_attver=51511040);
ALTER TABLE ONLY public.mcp_feedback ALTER COLUMN created_at SET (pg_attver=51511040);
ALTER TABLE ONLY public.mcp_feedback ALTER COLUMN about SET (pg_attver=52766472);

--
-- Name: media; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.media (
    id uuid NOT NULL,
    org_id uuid NOT NULL,
    project_id uuid NOT NULL,
    uploader_id uuid NOT NULL,
    kind text NOT NULL,
    media_type text NOT NULL,
    size bigint NOT NULL,
    sha256 text NOT NULL,
    width bigint,
    height bigint,
    caption text NOT NULL,
    object jsonb,
    preview_object jsonb,
    poster_id uuid,
    state text DEFAULT 'uploading'::text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    ready_at timestamp with time zone,
    expires_at timestamp with time zone,
    deleted_at timestamp with time zone,
    swept_at timestamp with time zone,
    CONSTRAINT media_caption_check CHECK (((char_length(caption) >= 1) AND (char_length(caption) <= 200))),
    CONSTRAINT media_check CHECK ((((kind = 'image'::text) AND (media_type ~~ 'image/%'::text) AND (size <= 10485760)) OR ((kind = 'video'::text) AND (media_type ~~ 'video/%'::text) AND (size <= 52428800)) OR ((kind = 'html'::text) AND (media_type = 'text/html'::text) AND (size <= 2097152)))),
    CONSTRAINT media_check1 CHECK (((state <> 'ready'::text) OR ((object IS NOT NULL) AND (ready_at IS NOT NULL)))),
    CONSTRAINT media_check2 CHECK (((state = 'deleted'::text) = (deleted_at IS NOT NULL))),
    CONSTRAINT media_check3 CHECK (((swept_at IS NULL) OR (state = 'deleted'::text))),
    CONSTRAINT media_check4 CHECK (((poster_id IS NULL) OR (poster_id <> id))),
    CONSTRAINT media_height_check CHECK (((height >= 1) AND (height <= 8000))),
    CONSTRAINT media_kind_check CHECK ((kind = ANY (ARRAY['image'::text, 'video'::text, 'html'::text]))),
    CONSTRAINT media_media_type_check CHECK ((media_type = ANY (ARRAY['image/png'::text, 'image/jpeg'::text, 'image/webp'::text, 'image/gif'::text, 'video/mp4'::text, 'video/webm'::text, 'text/html'::text]))),
    CONSTRAINT media_sha256_check CHECK ((sha256 ~ '^[0-9a-f]{64}$'::text)),
    CONSTRAINT media_size_check CHECK ((size >= 1)),
    CONSTRAINT media_state_check CHECK ((state = ANY (ARRAY['uploading'::text, 'ready'::text, 'deleted'::text]))),
    CONSTRAINT media_width_check CHECK (((width >= 1) AND (width <= 8000)))
);
ALTER TABLE ONLY public.media ALTER COLUMN id SET (pg_attver=52831896);
ALTER TABLE ONLY public.media ALTER COLUMN org_id SET (pg_attver=52831896);
ALTER TABLE ONLY public.media ALTER COLUMN project_id SET (pg_attver=52831896);
ALTER TABLE ONLY public.media ALTER COLUMN uploader_id SET (pg_attver=52831896);
ALTER TABLE ONLY public.media ALTER COLUMN kind SET (pg_attver=52831896);
ALTER TABLE ONLY public.media ALTER COLUMN media_type SET (pg_attver=52831896);
ALTER TABLE ONLY public.media ALTER COLUMN size SET (pg_attver=52831896);
ALTER TABLE ONLY public.media ALTER COLUMN sha256 SET (pg_attver=52831896);
ALTER TABLE ONLY public.media ALTER COLUMN width SET (pg_attver=52831896);
ALTER TABLE ONLY public.media ALTER COLUMN height SET (pg_attver=52831896);
ALTER TABLE ONLY public.media ALTER COLUMN caption SET (pg_attver=52831896);
ALTER TABLE ONLY public.media ALTER COLUMN object SET (pg_attver=52831896);
ALTER TABLE ONLY public.media ALTER COLUMN preview_object SET (pg_attver=52831896);
ALTER TABLE ONLY public.media ALTER COLUMN poster_id SET (pg_attver=52831896);
ALTER TABLE ONLY public.media ALTER COLUMN state SET (pg_attver=52831896);
ALTER TABLE ONLY public.media ALTER COLUMN created_at SET (pg_attver=52831896);
ALTER TABLE ONLY public.media ALTER COLUMN ready_at SET (pg_attver=52831896);
ALTER TABLE ONLY public.media ALTER COLUMN expires_at SET (pg_attver=52831896);
ALTER TABLE ONLY public.media ALTER COLUMN deleted_at SET (pg_attver=52831896);
ALTER TABLE ONLY public.media ALTER COLUMN swept_at SET (pg_attver=52831896);

--
-- Name: media_attachments; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.media_attachments (
    id uuid NOT NULL,
    media_id uuid NOT NULL,
    target_kind text NOT NULL,
    target_id text NOT NULL,
    side text,
    pair text,
    source text NOT NULL,
    generation bigint,
    walkthrough_index bigint,
    head_sha text,
    attached_by uuid NOT NULL,
    attached_at timestamp with time zone DEFAULT now() NOT NULL,
    removed_by uuid,
    removed_at timestamp with time zone,
    CONSTRAINT media_attachments_check CHECK (((removed_at IS NULL) = (removed_by IS NULL))),
    CONSTRAINT media_attachments_check1 CHECK (((head_sha IS NULL) OR (target_kind = 'change'::text))),
    CONSTRAINT media_attachments_head_sha_check CHECK ((head_sha ~ '^[0-9a-f]{40}([0-9a-f]{24})?$'::text)),
    CONSTRAINT media_attachments_pair_check CHECK ((pair ~ '^[a-z0-9][a-z0-9-]{0,39}$'::text)),
    CONSTRAINT media_attachments_side_check CHECK ((side = ANY (ARRAY['before'::text, 'after'::text]))),
    CONSTRAINT media_attachments_target_id_check CHECK (((octet_length(target_id) >= 1) AND (octet_length(target_id) <= 128))),
    CONSTRAINT media_attachments_walkthrough_index_check CHECK (((walkthrough_index >= 0) AND (walkthrough_index <= 7)))
);
ALTER TABLE ONLY public.media_attachments ALTER COLUMN id SET (pg_attver=52908880);
ALTER TABLE ONLY public.media_attachments ALTER COLUMN media_id SET (pg_attver=52908880);
ALTER TABLE ONLY public.media_attachments ALTER COLUMN target_kind SET (pg_attver=52908880);
ALTER TABLE ONLY public.media_attachments ALTER COLUMN target_id SET (pg_attver=52908880);
ALTER TABLE ONLY public.media_attachments ALTER COLUMN side SET (pg_attver=52908880);
ALTER TABLE ONLY public.media_attachments ALTER COLUMN pair SET (pg_attver=52908880);
ALTER TABLE ONLY public.media_attachments ALTER COLUMN source SET (pg_attver=52908880);
ALTER TABLE ONLY public.media_attachments ALTER COLUMN generation SET (pg_attver=52908880);
ALTER TABLE ONLY public.media_attachments ALTER COLUMN walkthrough_index SET (pg_attver=52908880);
ALTER TABLE ONLY public.media_attachments ALTER COLUMN head_sha SET (pg_attver=52908880);
ALTER TABLE ONLY public.media_attachments ALTER COLUMN attached_by SET (pg_attver=52908880);
ALTER TABLE ONLY public.media_attachments ALTER COLUMN attached_at SET (pg_attver=52908880);
ALTER TABLE ONLY public.media_attachments ALTER COLUMN removed_by SET (pg_attver=52908880);
ALTER TABLE ONLY public.media_attachments ALTER COLUMN removed_at SET (pg_attver=52908880);

--
-- Name: media_links; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.media_links (
    id uuid NOT NULL,
    signature_sha256 text NOT NULL,
    media_id uuid NOT NULL,
    rendition text NOT NULL,
    member_id uuid NOT NULL,
    grant_id uuid NOT NULL,
    key_version bigint NOT NULL,
    expires_at timestamp with time zone NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT media_links_check CHECK (((expires_at > created_at) AND (expires_at <= (created_at + '24:00:00'::interval)))),
    CONSTRAINT media_links_key_version_check CHECK ((key_version >= 1)),
    CONSTRAINT media_links_rendition_check CHECK ((rendition = ANY (ARRAY['original'::text, 'preview'::text]))),
    CONSTRAINT media_links_signature_sha256_check CHECK ((signature_sha256 ~ '^[0-9a-f]{64}$'::text))
);
ALTER TABLE ONLY public.media_links ALTER COLUMN id SET (pg_attver=52961456);
ALTER TABLE ONLY public.media_links ALTER COLUMN signature_sha256 SET (pg_attver=52961456);
ALTER TABLE ONLY public.media_links ALTER COLUMN media_id SET (pg_attver=52961456);
ALTER TABLE ONLY public.media_links ALTER COLUMN rendition SET (pg_attver=52961456);
ALTER TABLE ONLY public.media_links ALTER COLUMN member_id SET (pg_attver=52961456);
ALTER TABLE ONLY public.media_links ALTER COLUMN grant_id SET (pg_attver=52961456);
ALTER TABLE ONLY public.media_links ALTER COLUMN key_version SET (pg_attver=52961456);
ALTER TABLE ONLY public.media_links ALTER COLUMN expires_at SET (pg_attver=52961456);
ALTER TABLE ONLY public.media_links ALTER COLUMN created_at SET (pg_attver=52961456);

--
-- Name: member_coding_subscriptions; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.member_coding_subscriptions (
    user_id uuid NOT NULL,
    claude_saved_at timestamp with time zone,
    codex_saved_at timestamp with time zone,
    codex_revision bigint DEFAULT 0 NOT NULL,
    codex_handoff text,
    CONSTRAINT member_coding_subscriptions_codex_handoff_check CHECK (((codex_handoff IS NULL) OR (length(codex_handoff) <= 32768))),
    CONSTRAINT member_coding_subscriptions_codex_revision_check CHECK ((codex_revision >= 0))
);
ALTER TABLE ONLY public.member_coding_subscriptions ALTER COLUMN user_id SET (pg_attver=49826744);
ALTER TABLE ONLY public.member_coding_subscriptions ALTER COLUMN claude_saved_at SET (pg_attver=49826744);
ALTER TABLE ONLY public.member_coding_subscriptions ALTER COLUMN codex_saved_at SET (pg_attver=49826744);
ALTER TABLE ONLY public.member_coding_subscriptions ALTER COLUMN codex_revision SET (pg_attver=49826744);
ALTER TABLE ONLY public.member_coding_subscriptions ALTER COLUMN codex_handoff SET (pg_attver=49826744);

--
-- Name: member_connect_choices; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.member_connect_choices (
    org_id uuid NOT NULL,
    member_id uuid NOT NULL,
    choice text NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT member_connect_choices_choice_check CHECK ((choice = 'browser_only'::text))
);
ALTER TABLE ONLY public.member_connect_choices ALTER COLUMN org_id SET (pg_attver=54927872);
ALTER TABLE ONLY public.member_connect_choices ALTER COLUMN member_id SET (pg_attver=54927872);
ALTER TABLE ONLY public.member_connect_choices ALTER COLUMN choice SET (pg_attver=54927872);
ALTER TABLE ONLY public.member_connect_choices ALTER COLUMN updated_at SET (pg_attver=54927872);

--
-- Name: member_github_accounts; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.member_github_accounts (
    user_id uuid NOT NULL,
    github_user_id bigint NOT NULL,
    login text NOT NULL,
    linked_at timestamp with time zone DEFAULT now() NOT NULL,
    reach jsonb
);
ALTER TABLE ONLY public.member_github_accounts ALTER COLUMN user_id SET (pg_attver=50034280);
ALTER TABLE ONLY public.member_github_accounts ALTER COLUMN github_user_id SET (pg_attver=50034280);
ALTER TABLE ONLY public.member_github_accounts ALTER COLUMN login SET (pg_attver=50034280);
ALTER TABLE ONLY public.member_github_accounts ALTER COLUMN linked_at SET (pg_attver=50034280);
ALTER TABLE ONLY public.member_github_accounts ALTER COLUMN reach SET (pg_attver=51880640);

--
-- Name: member_notification_profiles; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.member_notification_profiles (
    org_id uuid NOT NULL,
    member_id uuid NOT NULL,
    target text NOT NULL,
    profile text NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT member_notification_profiles_profile_check CHECK ((profile = ANY (ARRAY['all'::text, 'balanced'::text, 'none'::text]))),
    CONSTRAINT member_notification_profiles_target_check CHECK (((char_length(target) >= 1) AND (char_length(target) <= 64)))
);
ALTER TABLE ONLY public.member_notification_profiles ALTER COLUMN org_id SET (pg_attver=54197912);
ALTER TABLE ONLY public.member_notification_profiles ALTER COLUMN member_id SET (pg_attver=54197912);
ALTER TABLE ONLY public.member_notification_profiles ALTER COLUMN target SET (pg_attver=54197912);
ALTER TABLE ONLY public.member_notification_profiles ALTER COLUMN profile SET (pg_attver=54197912);
ALTER TABLE ONLY public.member_notification_profiles ALTER COLUMN updated_at SET (pg_attver=54197912);

--
-- Name: member_update_choices; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.member_update_choices (
    org_id uuid NOT NULL,
    member_id uuid NOT NULL,
    choice text NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT member_update_choices_choice_check CHECK ((choice = ANY (ARRAY['slack'::text, 'declined'::text])))
);
ALTER TABLE ONLY public.member_update_choices ALTER COLUMN org_id SET (pg_attver=54069984);
ALTER TABLE ONLY public.member_update_choices ALTER COLUMN member_id SET (pg_attver=54069984);
ALTER TABLE ONLY public.member_update_choices ALTER COLUMN choice SET (pg_attver=54069984);
ALTER TABLE ONLY public.member_update_choices ALTER COLUMN updated_at SET (pg_attver=54069984);

--
-- Name: memberships; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.memberships (
    org_id uuid NOT NULL,
    user_id uuid NOT NULL,
    kind text DEFAULT 'member'::text NOT NULL,
    active boolean DEFAULT true NOT NULL,
    suspended_at timestamp with time zone,
    CONSTRAINT memberships_kind_check CHECK ((kind = ANY (ARRAY['member'::text, 'guest'::text])))
);
ALTER TABLE ONLY public.memberships ALTER COLUMN org_id SET (pg_attver=45649336);
ALTER TABLE ONLY public.memberships ALTER COLUMN user_id SET (pg_attver=45649336);
ALTER TABLE ONLY public.memberships ALTER COLUMN kind SET (pg_attver=45649336);
ALTER TABLE ONLY public.memberships ALTER COLUMN active SET (pg_attver=45649336);
ALTER TABLE ONLY public.memberships ALTER COLUMN suspended_at SET (pg_attver=52499368);

--
-- Name: memory_dream_owners; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.memory_dream_owners (
    org_id uuid NOT NULL,
    owner_id uuid NOT NULL,
    enabled boolean DEFAULT true NOT NULL,
    next_due_at timestamp with time zone DEFAULT now() NOT NULL,
    last_run_at timestamp with time zone,
    capture_failures bigint DEFAULT 0 NOT NULL,
    dropped bigint DEFAULT 0 NOT NULL,
    expired bigint DEFAULT 0 NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY public.memory_dream_owners ALTER COLUMN org_id SET (pg_attver=50523312);
ALTER TABLE ONLY public.memory_dream_owners ALTER COLUMN owner_id SET (pg_attver=50523312);
ALTER TABLE ONLY public.memory_dream_owners ALTER COLUMN enabled SET (pg_attver=50523312);
ALTER TABLE ONLY public.memory_dream_owners ALTER COLUMN next_due_at SET (pg_attver=50523312);
ALTER TABLE ONLY public.memory_dream_owners ALTER COLUMN last_run_at SET (pg_attver=50523312);
ALTER TABLE ONLY public.memory_dream_owners ALTER COLUMN capture_failures SET (pg_attver=50523312);
ALTER TABLE ONLY public.memory_dream_owners ALTER COLUMN dropped SET (pg_attver=50523312);
ALTER TABLE ONLY public.memory_dream_owners ALTER COLUMN expired SET (pg_attver=50523312);
ALTER TABLE ONLY public.memory_dream_owners ALTER COLUMN updated_at SET (pg_attver=50523312);

--
-- Name: memory_dream_runs; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.memory_dream_runs (
    id uuid NOT NULL,
    org_id uuid NOT NULL,
    owner_id uuid NOT NULL,
    state text NOT NULL,
    lease_until timestamp with time zone NOT NULL,
    snapshot_revision uuid,
    snapshot_sequence bigint NOT NULL,
    suppression_sequence bigint NOT NULL,
    evidence_ids uuid[] NOT NULL,
    conversation_id uuid,
    dispatch_operation text,
    proposal_sha256 text,
    outcome jsonb,
    error text,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT memory_dream_runs_state_check CHECK ((state = ANY (ARRAY['proposing'::text, 'applied'::text, 'no_change'::text, 'rejected'::text, 'stale'::text, 'expired'::text, 'failed'::text])))
);
ALTER TABLE ONLY public.memory_dream_runs ALTER COLUMN id SET (pg_attver=50591144);
ALTER TABLE ONLY public.memory_dream_runs ALTER COLUMN org_id SET (pg_attver=50591144);
ALTER TABLE ONLY public.memory_dream_runs ALTER COLUMN owner_id SET (pg_attver=50591144);
ALTER TABLE ONLY public.memory_dream_runs ALTER COLUMN state SET (pg_attver=50591144);
ALTER TABLE ONLY public.memory_dream_runs ALTER COLUMN lease_until SET (pg_attver=50591144);
ALTER TABLE ONLY public.memory_dream_runs ALTER COLUMN snapshot_revision SET (pg_attver=50591144);
ALTER TABLE ONLY public.memory_dream_runs ALTER COLUMN snapshot_sequence SET (pg_attver=50591144);
ALTER TABLE ONLY public.memory_dream_runs ALTER COLUMN suppression_sequence SET (pg_attver=50591144);
ALTER TABLE ONLY public.memory_dream_runs ALTER COLUMN evidence_ids SET (pg_attver=50591144);
ALTER TABLE ONLY public.memory_dream_runs ALTER COLUMN conversation_id SET (pg_attver=50591144);
ALTER TABLE ONLY public.memory_dream_runs ALTER COLUMN dispatch_operation SET (pg_attver=50591144);
ALTER TABLE ONLY public.memory_dream_runs ALTER COLUMN proposal_sha256 SET (pg_attver=50591144);
ALTER TABLE ONLY public.memory_dream_runs ALTER COLUMN outcome SET (pg_attver=50591144);
ALTER TABLE ONLY public.memory_dream_runs ALTER COLUMN error SET (pg_attver=50591144);
ALTER TABLE ONLY public.memory_dream_runs ALTER COLUMN created_at SET (pg_attver=50591144);
ALTER TABLE ONLY public.memory_dream_runs ALTER COLUMN updated_at SET (pg_attver=50591144);

--
-- Name: memory_evidence; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.memory_evidence (
    id uuid NOT NULL,
    org_id uuid NOT NULL,
    owner_id uuid NOT NULL,
    source_kind text DEFAULT 'human_message'::text NOT NULL,
    conversation_id uuid NOT NULL,
    source_operation_id text NOT NULL,
    excerpt text,
    digest text NOT NULL,
    captured_at timestamp with time zone DEFAULT now() NOT NULL,
    expires_at timestamp with time zone NOT NULL,
    state text DEFAULT 'pending'::text NOT NULL,
    run_id uuid,
    attempts bigint DEFAULT 0 NOT NULL,
    outcome text,
    CONSTRAINT memory_evidence_excerpt_check CHECK (((excerpt IS NULL) OR (length(excerpt) <= 2000))),
    CONSTRAINT memory_evidence_source_kind_check CHECK ((source_kind = 'human_message'::text)),
    CONSTRAINT memory_evidence_state_check CHECK ((state = ANY (ARRAY['pending'::text, 'claimed'::text, 'settled'::text, 'expired'::text, 'dropped'::text, 'revoked'::text, 'failed'::text])))
);
ALTER TABLE ONLY public.memory_evidence ALTER COLUMN id SET (pg_attver=50551368);
ALTER TABLE ONLY public.memory_evidence ALTER COLUMN org_id SET (pg_attver=50551368);
ALTER TABLE ONLY public.memory_evidence ALTER COLUMN owner_id SET (pg_attver=50551368);
ALTER TABLE ONLY public.memory_evidence ALTER COLUMN source_kind SET (pg_attver=50551368);
ALTER TABLE ONLY public.memory_evidence ALTER COLUMN conversation_id SET (pg_attver=50551368);
ALTER TABLE ONLY public.memory_evidence ALTER COLUMN source_operation_id SET (pg_attver=50551368);
ALTER TABLE ONLY public.memory_evidence ALTER COLUMN excerpt SET (pg_attver=50551368);
ALTER TABLE ONLY public.memory_evidence ALTER COLUMN digest SET (pg_attver=50551368);
ALTER TABLE ONLY public.memory_evidence ALTER COLUMN captured_at SET (pg_attver=50551368);
ALTER TABLE ONLY public.memory_evidence ALTER COLUMN expires_at SET (pg_attver=50551368);
ALTER TABLE ONLY public.memory_evidence ALTER COLUMN state SET (pg_attver=50551368);
ALTER TABLE ONLY public.memory_evidence ALTER COLUMN run_id SET (pg_attver=50551368);
ALTER TABLE ONLY public.memory_evidence ALTER COLUMN attempts SET (pg_attver=50551368);
ALTER TABLE ONLY public.memory_evidence ALTER COLUMN outcome SET (pg_attver=50551368);

--
-- Name: memory_fact_index; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.memory_fact_index (
    org_id uuid NOT NULL,
    owner_id uuid NOT NULL,
    fact_id uuid NOT NULL,
    version bigint NOT NULL,
    origin text NOT NULL,
    protected boolean NOT NULL,
    digest text NOT NULL,
    object_ref jsonb NOT NULL,
    title text NOT NULL,
    search tsvector NOT NULL,
    valid_until date,
    updated_at timestamp with time zone NOT NULL,
    CONSTRAINT memory_fact_index_origin_check CHECK ((origin = ANY (ARRAY['explicit'::text, 'inferred'::text]))),
    CONSTRAINT memory_fact_index_version_check CHECK ((version >= 1))
);
ALTER TABLE ONLY public.memory_fact_index ALTER COLUMN org_id SET (pg_attver=50465616);
ALTER TABLE ONLY public.memory_fact_index ALTER COLUMN owner_id SET (pg_attver=50465616);
ALTER TABLE ONLY public.memory_fact_index ALTER COLUMN fact_id SET (pg_attver=50465616);
ALTER TABLE ONLY public.memory_fact_index ALTER COLUMN version SET (pg_attver=50465616);
ALTER TABLE ONLY public.memory_fact_index ALTER COLUMN origin SET (pg_attver=50465616);
ALTER TABLE ONLY public.memory_fact_index ALTER COLUMN protected SET (pg_attver=50465616);
ALTER TABLE ONLY public.memory_fact_index ALTER COLUMN digest SET (pg_attver=50465616);
ALTER TABLE ONLY public.memory_fact_index ALTER COLUMN object_ref SET (pg_attver=50465616);
ALTER TABLE ONLY public.memory_fact_index ALTER COLUMN title SET (pg_attver=50465616);
ALTER TABLE ONLY public.memory_fact_index ALTER COLUMN search SET (pg_attver=50465616);
ALTER TABLE ONLY public.memory_fact_index ALTER COLUMN valid_until SET (pg_attver=50465616);
ALTER TABLE ONLY public.memory_fact_index ALTER COLUMN updated_at SET (pg_attver=50465616);

--
-- Name: memory_heads; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.memory_heads (
    org_id uuid NOT NULL,
    owner_id uuid NOT NULL,
    revision uuid,
    sequence bigint DEFAULT 0 NOT NULL,
    suppression_sequence bigint DEFAULT 0 NOT NULL
);
ALTER TABLE ONLY public.memory_heads ALTER COLUMN org_id SET (pg_attver=50413872);
ALTER TABLE ONLY public.memory_heads ALTER COLUMN owner_id SET (pg_attver=50413872);
ALTER TABLE ONLY public.memory_heads ALTER COLUMN revision SET (pg_attver=50413872);
ALTER TABLE ONLY public.memory_heads ALTER COLUMN sequence SET (pg_attver=50413872);
ALTER TABLE ONLY public.memory_heads ALTER COLUMN suppression_sequence SET (pg_attver=50413872);

--
-- Name: memory_lesson_offers; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.memory_lesson_offers (
    id uuid NOT NULL,
    org_id uuid NOT NULL,
    owner_id uuid NOT NULL,
    run_id uuid NOT NULL,
    digest text NOT NULL,
    title text NOT NULL,
    body text NOT NULL,
    applies_to text[] DEFAULT '{}'::text[] NOT NULL,
    evidence_ids uuid[] NOT NULL,
    state text DEFAULT 'offered'::text NOT NULL,
    project_id uuid,
    document_id uuid,
    revision uuid,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    decided_at timestamp with time zone,
    CONSTRAINT memory_lesson_offers_body_check CHECK ((length(body) <= 4000)),
    CONSTRAINT memory_lesson_offers_state_check CHECK ((state = ANY (ARRAY['offered'::text, 'shared'::text, 'declined'::text]))),
    CONSTRAINT memory_lesson_offers_title_check CHECK (((length(title) >= 1) AND (length(title) <= 200)))
);
ALTER TABLE ONLY public.memory_lesson_offers ALTER COLUMN id SET (pg_attver=50626128);
ALTER TABLE ONLY public.memory_lesson_offers ALTER COLUMN org_id SET (pg_attver=50626128);
ALTER TABLE ONLY public.memory_lesson_offers ALTER COLUMN owner_id SET (pg_attver=50626128);
ALTER TABLE ONLY public.memory_lesson_offers ALTER COLUMN run_id SET (pg_attver=50626128);
ALTER TABLE ONLY public.memory_lesson_offers ALTER COLUMN digest SET (pg_attver=50626128);
ALTER TABLE ONLY public.memory_lesson_offers ALTER COLUMN title SET (pg_attver=50626128);
ALTER TABLE ONLY public.memory_lesson_offers ALTER COLUMN body SET (pg_attver=50626128);
ALTER TABLE ONLY public.memory_lesson_offers ALTER COLUMN applies_to SET (pg_attver=50626128);
ALTER TABLE ONLY public.memory_lesson_offers ALTER COLUMN evidence_ids SET (pg_attver=50626128);
ALTER TABLE ONLY public.memory_lesson_offers ALTER COLUMN state SET (pg_attver=50626128);
ALTER TABLE ONLY public.memory_lesson_offers ALTER COLUMN project_id SET (pg_attver=50626128);
ALTER TABLE ONLY public.memory_lesson_offers ALTER COLUMN document_id SET (pg_attver=50626128);
ALTER TABLE ONLY public.memory_lesson_offers ALTER COLUMN revision SET (pg_attver=50626128);
ALTER TABLE ONLY public.memory_lesson_offers ALTER COLUMN created_at SET (pg_attver=50626128);
ALTER TABLE ONLY public.memory_lesson_offers ALTER COLUMN decided_at SET (pg_attver=50626128);

--
-- Name: memory_publications; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.memory_publications (
    revision uuid NOT NULL,
    org_id uuid NOT NULL,
    owner_id uuid NOT NULL,
    parent_revision uuid,
    sequence bigint NOT NULL,
    actor_id uuid NOT NULL,
    operation_id text NOT NULL,
    request_sha256 text NOT NULL,
    manifest_ref jsonb NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT memory_publications_operation_id_check CHECK (((length(operation_id) >= 1) AND (length(operation_id) <= 300)))
);
ALTER TABLE ONLY public.memory_publications ALTER COLUMN revision SET (pg_attver=50431696);
ALTER TABLE ONLY public.memory_publications ALTER COLUMN org_id SET (pg_attver=50431696);
ALTER TABLE ONLY public.memory_publications ALTER COLUMN owner_id SET (pg_attver=50431696);
ALTER TABLE ONLY public.memory_publications ALTER COLUMN parent_revision SET (pg_attver=50431696);
ALTER TABLE ONLY public.memory_publications ALTER COLUMN sequence SET (pg_attver=50431696);
ALTER TABLE ONLY public.memory_publications ALTER COLUMN actor_id SET (pg_attver=50431696);
ALTER TABLE ONLY public.memory_publications ALTER COLUMN operation_id SET (pg_attver=50431696);
ALTER TABLE ONLY public.memory_publications ALTER COLUMN request_sha256 SET (pg_attver=50431696);
ALTER TABLE ONLY public.memory_publications ALTER COLUMN manifest_ref SET (pg_attver=50431696);
ALTER TABLE ONLY public.memory_publications ALTER COLUMN created_at SET (pg_attver=50431696);

--
-- Name: memory_suppressions; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.memory_suppressions (
    id uuid NOT NULL,
    org_id uuid NOT NULL,
    owner_id uuid NOT NULL,
    fact_id uuid,
    digest text,
    word_hashes text[] DEFAULT '{}'::text[] NOT NULL,
    evidence_refs text[] DEFAULT '{}'::text[] NOT NULL,
    forgotten_by uuid NOT NULL,
    forget_operation text NOT NULL,
    forgotten_at timestamp with time zone DEFAULT now() NOT NULL,
    restored_at timestamp with time zone,
    restored_by uuid,
    restore_operation text
);
ALTER TABLE ONLY public.memory_suppressions ALTER COLUMN id SET (pg_attver=50490072);
ALTER TABLE ONLY public.memory_suppressions ALTER COLUMN org_id SET (pg_attver=50490072);
ALTER TABLE ONLY public.memory_suppressions ALTER COLUMN owner_id SET (pg_attver=50490072);
ALTER TABLE ONLY public.memory_suppressions ALTER COLUMN fact_id SET (pg_attver=50490072);
ALTER TABLE ONLY public.memory_suppressions ALTER COLUMN digest SET (pg_attver=50490072);
ALTER TABLE ONLY public.memory_suppressions ALTER COLUMN word_hashes SET (pg_attver=50490072);
ALTER TABLE ONLY public.memory_suppressions ALTER COLUMN evidence_refs SET (pg_attver=50490072);
ALTER TABLE ONLY public.memory_suppressions ALTER COLUMN forgotten_by SET (pg_attver=50490072);
ALTER TABLE ONLY public.memory_suppressions ALTER COLUMN forget_operation SET (pg_attver=50490072);
ALTER TABLE ONLY public.memory_suppressions ALTER COLUMN forgotten_at SET (pg_attver=50490072);
ALTER TABLE ONLY public.memory_suppressions ALTER COLUMN restored_at SET (pg_attver=50490072);
ALTER TABLE ONLY public.memory_suppressions ALTER COLUMN restored_by SET (pg_attver=50490072);
ALTER TABLE ONLY public.memory_suppressions ALTER COLUMN restore_operation SET (pg_attver=50490072);

--
-- Name: model_aggregate_budgets; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.model_aggregate_budgets (
    id uuid NOT NULL,
    tenant_id text NOT NULL,
    org_id uuid NOT NULL,
    window_start timestamp with time zone NOT NULL,
    deadline timestamp with time zone NOT NULL,
    max_calls bigint NOT NULL,
    max_input_bytes bigint NOT NULL,
    max_output_bytes bigint NOT NULL,
    coding_max_calls bigint,
    CONSTRAINT model_aggregate_budgets_max_calls_check CHECK (((max_calls >= 1) AND (max_calls <= 10000))),
    CONSTRAINT model_aggregate_budgets_max_input_bytes_check CHECK (((max_input_bytes >= 1024) AND (max_input_bytes <= 1073741824))),
    CONSTRAINT model_aggregate_budgets_max_output_bytes_check CHECK (((max_output_bytes >= 1024) AND (max_output_bytes <= 268435456)))
);
ALTER TABLE ONLY public.model_aggregate_budgets ALTER COLUMN id SET (pg_attver=47455304);
ALTER TABLE ONLY public.model_aggregate_budgets ALTER COLUMN tenant_id SET (pg_attver=47455304);
ALTER TABLE ONLY public.model_aggregate_budgets ALTER COLUMN org_id SET (pg_attver=47455304);
ALTER TABLE ONLY public.model_aggregate_budgets ALTER COLUMN window_start SET (pg_attver=47455304);
ALTER TABLE ONLY public.model_aggregate_budgets ALTER COLUMN deadline SET (pg_attver=47455304);
ALTER TABLE ONLY public.model_aggregate_budgets ALTER COLUMN max_calls SET (pg_attver=47455304);
ALTER TABLE ONLY public.model_aggregate_budgets ALTER COLUMN max_input_bytes SET (pg_attver=47455304);
ALTER TABLE ONLY public.model_aggregate_budgets ALTER COLUMN max_output_bytes SET (pg_attver=47455304);
ALTER TABLE ONLY public.model_aggregate_budgets ALTER COLUMN coding_max_calls SET (pg_attver=52266384);

--
-- Name: model_call_permits; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.model_call_permits (
    aggregate_budget_id uuid NOT NULL,
    call_id uuid NOT NULL,
    tenant_id text NOT NULL,
    org_id uuid NOT NULL,
    actor_id uuid NOT NULL,
    conversation_id uuid NOT NULL,
    session_id text NOT NULL,
    scope jsonb NOT NULL,
    interactive_budget_id uuid,
    connection_id uuid,
    connection_revision bigint NOT NULL,
    provider text NOT NULL,
    model_id text NOT NULL,
    request_hash text NOT NULL,
    permit_hash text NOT NULL,
    permit_expires_at timestamp with time zone NOT NULL,
    deadline timestamp with time zone NOT NULL,
    input_reserved bigint NOT NULL,
    output_reserved bigint NOT NULL,
    max_output_tokens bigint NOT NULL,
    wire_sha256 text,
    wire_input_bytes bigint,
    lease_id uuid,
    claimed_at timestamp with time zone,
    completion jsonb,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    native_call boolean DEFAULT false NOT NULL,
    provider_connection_id uuid,
    class text DEFAULT 'conversation'::text NOT NULL,
    CONSTRAINT model_call_permits_check1 CHECK ((((lease_id IS NULL) AND (wire_sha256 IS NULL) AND (claimed_at IS NULL) AND (wire_input_bytes IS NULL)) OR ((lease_id IS NOT NULL) AND (wire_sha256 IS NOT NULL) AND (claimed_at IS NOT NULL) AND (wire_input_bytes IS NOT NULL)))),
    CONSTRAINT model_call_permits_connection_revision_check CHECK ((connection_revision > 0)),
    CONSTRAINT model_call_permits_input_reserved_check CHECK ((input_reserved > 0)),
    CONSTRAINT model_call_permits_max_output_tokens_check CHECK ((max_output_tokens > 0)),
    CONSTRAINT model_call_permits_model_id_check CHECK (((length(model_id) >= 1) AND (length(model_id) <= 256))),
    CONSTRAINT model_call_permits_output_reserved_check CHECK ((output_reserved > 0)),
    CONSTRAINT model_call_permits_permit_hash_check CHECK ((length(permit_hash) = 64)),
    CONSTRAINT model_call_permits_request_hash_check CHECK ((length(request_hash) = 64)),
    CONSTRAINT model_call_permits_session_id_check CHECK (((length(session_id) >= 1) AND (length(session_id) <= 256))),
    CONSTRAINT model_call_permits_wire_input_bytes_check CHECK ((wire_input_bytes >= 0)),
    CONSTRAINT model_call_permits_wire_sha256_check CHECK ((length(wire_sha256) = 64)),
    CONSTRAINT native_vertex_accounting CHECK (((NOT native_call) OR (provider = 'google.vertex.chat'::text)))
);
ALTER TABLE ONLY public.model_call_permits ALTER COLUMN aggregate_budget_id SET (pg_attver=47482712);
ALTER TABLE ONLY public.model_call_permits ALTER COLUMN call_id SET (pg_attver=47482712);
ALTER TABLE ONLY public.model_call_permits ALTER COLUMN tenant_id SET (pg_attver=47482712);
ALTER TABLE ONLY public.model_call_permits ALTER COLUMN org_id SET (pg_attver=47482712);
ALTER TABLE ONLY public.model_call_permits ALTER COLUMN actor_id SET (pg_attver=47482712);
ALTER TABLE ONLY public.model_call_permits ALTER COLUMN conversation_id SET (pg_attver=47482712);
ALTER TABLE ONLY public.model_call_permits ALTER COLUMN session_id SET (pg_attver=47482712);
ALTER TABLE ONLY public.model_call_permits ALTER COLUMN scope SET (pg_attver=47482712);
ALTER TABLE ONLY public.model_call_permits ALTER COLUMN interactive_budget_id SET (pg_attver=47482712);
ALTER TABLE ONLY public.model_call_permits ALTER COLUMN connection_id SET (pg_attver=47482712);
ALTER TABLE ONLY public.model_call_permits ALTER COLUMN connection_revision SET (pg_attver=47482712);
ALTER TABLE ONLY public.model_call_permits ALTER COLUMN provider SET (pg_attver=47482712);
ALTER TABLE ONLY public.model_call_permits ALTER COLUMN model_id SET (pg_attver=47482712);
ALTER TABLE ONLY public.model_call_permits ALTER COLUMN request_hash SET (pg_attver=47482712);
ALTER TABLE ONLY public.model_call_permits ALTER COLUMN permit_hash SET (pg_attver=47482712);
ALTER TABLE ONLY public.model_call_permits ALTER COLUMN permit_expires_at SET (pg_attver=47482712);
ALTER TABLE ONLY public.model_call_permits ALTER COLUMN deadline SET (pg_attver=47482712);
ALTER TABLE ONLY public.model_call_permits ALTER COLUMN input_reserved SET (pg_attver=47482712);
ALTER TABLE ONLY public.model_call_permits ALTER COLUMN output_reserved SET (pg_attver=47482712);
ALTER TABLE ONLY public.model_call_permits ALTER COLUMN max_output_tokens SET (pg_attver=47482712);
ALTER TABLE ONLY public.model_call_permits ALTER COLUMN wire_sha256 SET (pg_attver=47482712);
ALTER TABLE ONLY public.model_call_permits ALTER COLUMN wire_input_bytes SET (pg_attver=47482712);
ALTER TABLE ONLY public.model_call_permits ALTER COLUMN lease_id SET (pg_attver=47482712);
ALTER TABLE ONLY public.model_call_permits ALTER COLUMN claimed_at SET (pg_attver=47482712);
ALTER TABLE ONLY public.model_call_permits ALTER COLUMN completion SET (pg_attver=47482712);
ALTER TABLE ONLY public.model_call_permits ALTER COLUMN created_at SET (pg_attver=47482712);
ALTER TABLE ONLY public.model_call_permits ALTER COLUMN native_call SET (pg_attver=49353376);
ALTER TABLE ONLY public.model_call_permits ALTER COLUMN provider_connection_id SET (pg_attver=51771824);
ALTER TABLE ONLY public.model_call_permits ALTER COLUMN class SET (pg_attver=52263064);

--
-- Name: model_connections; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.model_connections (
    id uuid NOT NULL,
    org_id uuid NOT NULL,
    tenant_id text NOT NULL,
    provider text NOT NULL,
    ownership text NOT NULL,
    label text NOT NULL,
    revision bigint DEFAULT 1 NOT NULL,
    state text DEFAULT 'pending'::text NOT NULL,
    enrollment_id text,
    google_subject text,
    exchange_verified_at timestamp with time zone,
    inference_verified_at timestamp with time zone,
    is_default boolean DEFAULT false NOT NULL,
    authorized_by uuid,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    provider_binding jsonb,
    CONSTRAINT model_connections_check CHECK (((NOT is_default) OR (state = 'active'::text))),
    CONSTRAINT model_connections_label_check CHECK (((length(label) >= 1) AND (length(label) <= 120))),
    CONSTRAINT model_connections_ownership_check CHECK ((ownership = ANY (ARRAY['platform'::text, 'customer'::text]))),
    CONSTRAINT model_connections_revision_check CHECK ((revision > 0)),
    CONSTRAINT model_connections_state_check CHECK ((state = ANY (ARRAY['pending'::text, 'active'::text, 'revoked'::text]))),
    CONSTRAINT model_connections_tenant_id_check CHECK (((length(tenant_id) >= 1) AND (length(tenant_id) <= 128))),
    CONSTRAINT native_vertex_platform_owner CHECK (((provider <> 'google.vertex.chat'::text) OR (ownership = 'platform'::text)))
);
ALTER TABLE ONLY public.model_connections ALTER COLUMN id SET (pg_attver=47386400);
ALTER TABLE ONLY public.model_connections ALTER COLUMN org_id SET (pg_attver=47386400);
ALTER TABLE ONLY public.model_connections ALTER COLUMN tenant_id SET (pg_attver=47386400);
ALTER TABLE ONLY public.model_connections ALTER COLUMN provider SET (pg_attver=47386400);
ALTER TABLE ONLY public.model_connections ALTER COLUMN ownership SET (pg_attver=47386400);
ALTER TABLE ONLY public.model_connections ALTER COLUMN label SET (pg_attver=47386400);
ALTER TABLE ONLY public.model_connections ALTER COLUMN revision SET (pg_attver=47386400);
ALTER TABLE ONLY public.model_connections ALTER COLUMN state SET (pg_attver=47386400);
ALTER TABLE ONLY public.model_connections ALTER COLUMN enrollment_id SET (pg_attver=47386400);
ALTER TABLE ONLY public.model_connections ALTER COLUMN google_subject SET (pg_attver=47386400);
ALTER TABLE ONLY public.model_connections ALTER COLUMN exchange_verified_at SET (pg_attver=47386400);
ALTER TABLE ONLY public.model_connections ALTER COLUMN inference_verified_at SET (pg_attver=47386400);
ALTER TABLE ONLY public.model_connections ALTER COLUMN is_default SET (pg_attver=47386400);
ALTER TABLE ONLY public.model_connections ALTER COLUMN authorized_by SET (pg_attver=47386400);
ALTER TABLE ONLY public.model_connections ALTER COLUMN created_at SET (pg_attver=47386400);
ALTER TABLE ONLY public.model_connections ALTER COLUMN updated_at SET (pg_attver=47386400);
ALTER TABLE ONLY public.model_connections ALTER COLUMN provider_binding SET (pg_attver=49343224);

--
-- Name: model_interactive_budgets; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.model_interactive_budgets (
    id uuid NOT NULL,
    org_id uuid NOT NULL,
    conversation_id uuid NOT NULL,
    max_calls integer NOT NULL,
    max_input_bytes bigint NOT NULL,
    max_output_bytes bigint NOT NULL,
    max_output_tokens bigint NOT NULL,
    deadline timestamp with time zone NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    class text DEFAULT 'conversation'::text NOT NULL,
    CONSTRAINT model_interactive_budgets_max_input_bytes_check CHECK (((max_input_bytes >= 1024) AND (max_input_bytes <= 67108864))),
    CONSTRAINT model_interactive_budgets_max_output_bytes_check CHECK (((max_output_bytes >= 1024) AND (max_output_bytes <= 16777216))),
    CONSTRAINT model_interactive_budgets_max_output_tokens_check CHECK (((max_output_tokens >= 1) AND (max_output_tokens <= 65536)))
);
ALTER TABLE ONLY public.model_interactive_budgets ALTER COLUMN id SET (pg_attver=47434520);
ALTER TABLE ONLY public.model_interactive_budgets ALTER COLUMN org_id SET (pg_attver=47434520);
ALTER TABLE ONLY public.model_interactive_budgets ALTER COLUMN conversation_id SET (pg_attver=47434520);
ALTER TABLE ONLY public.model_interactive_budgets ALTER COLUMN max_calls SET (pg_attver=47434520);
ALTER TABLE ONLY public.model_interactive_budgets ALTER COLUMN max_input_bytes SET (pg_attver=47434520);
ALTER TABLE ONLY public.model_interactive_budgets ALTER COLUMN max_output_bytes SET (pg_attver=47434520);
ALTER TABLE ONLY public.model_interactive_budgets ALTER COLUMN max_output_tokens SET (pg_attver=47434520);
ALTER TABLE ONLY public.model_interactive_budgets ALTER COLUMN deadline SET (pg_attver=47434520);
ALTER TABLE ONLY public.model_interactive_budgets ALTER COLUMN created_at SET (pg_attver=47434520);
ALTER TABLE ONLY public.model_interactive_budgets ALTER COLUMN class SET (pg_attver=52251504);

--
-- Name: organizations; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.organizations (
    id uuid NOT NULL,
    name text NOT NULL,
    slug text NOT NULL,
    auth_revision bigint DEFAULT 1 NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY public.organizations ALTER COLUMN id SET (pg_attver=45631888);
ALTER TABLE ONLY public.organizations ALTER COLUMN name SET (pg_attver=45631888);
ALTER TABLE ONLY public.organizations ALTER COLUMN slug SET (pg_attver=45631888);
ALTER TABLE ONLY public.organizations ALTER COLUMN auth_revision SET (pg_attver=45631888);
ALTER TABLE ONLY public.organizations ALTER COLUMN created_at SET (pg_attver=45631888);

--
-- Name: our_git_repositories; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.our_git_repositories (
    id uuid NOT NULL,
    project_id uuid NOT NULL,
    full_name text NOT NULL,
    base_branch text NOT NULL,
    selected boolean DEFAULT false NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    legacy_policy boolean DEFAULT false NOT NULL,
    policy_checked_at timestamp with time zone,
    access_project_id uuid,
    CONSTRAINT our_git_repositories_base_branch_check CHECK (((length(base_branch) >= 1) AND (length(base_branch) <= 255))),
    CONSTRAINT our_git_repositories_full_name_check CHECK (((length(full_name) >= 3) AND (length(full_name) <= 255)))
);
ALTER TABLE ONLY public.our_git_repositories ALTER COLUMN id SET (pg_attver=50829696);
ALTER TABLE ONLY public.our_git_repositories ALTER COLUMN project_id SET (pg_attver=50829696);
ALTER TABLE ONLY public.our_git_repositories ALTER COLUMN full_name SET (pg_attver=50829696);
ALTER TABLE ONLY public.our_git_repositories ALTER COLUMN base_branch SET (pg_attver=50829696);
ALTER TABLE ONLY public.our_git_repositories ALTER COLUMN selected SET (pg_attver=50829696);
ALTER TABLE ONLY public.our_git_repositories ALTER COLUMN created_at SET (pg_attver=50829696);
ALTER TABLE ONLY public.our_git_repositories ALTER COLUMN legacy_policy SET (pg_attver=51684008);
ALTER TABLE ONLY public.our_git_repositories ALTER COLUMN policy_checked_at SET (pg_attver=51685640);
ALTER TABLE ONLY public.our_git_repositories ALTER COLUMN access_project_id SET (pg_attver=51800928);

--
-- Name: platform_telemetry_windows; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.platform_telemetry_windows (
    window_start timestamp with time zone NOT NULL,
    summary jsonb NOT NULL
);
ALTER TABLE ONLY public.platform_telemetry_windows ALTER COLUMN window_start SET (pg_attver=51783432);
ALTER TABLE ONLY public.platform_telemetry_windows ALTER COLUMN summary SET (pg_attver=51783432);

--
-- Name: project_build_candidates; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.project_build_candidates (
    project_id uuid NOT NULL,
    connection_id uuid NOT NULL,
    "position" integer NOT NULL,
    CONSTRAINT project_build_candidates_position_check CHECK ((("position" >= 0) AND ("position" < 32)))
);
ALTER TABLE ONLY public.project_build_candidates ALTER COLUMN project_id SET (pg_attver=52383840);
ALTER TABLE ONLY public.project_build_candidates ALTER COLUMN connection_id SET (pg_attver=52383840);
ALTER TABLE ONLY public.project_build_candidates ALTER COLUMN "position" SET (pg_attver=52383840);

--
-- Name: project_build_connections; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.project_build_connections (
    project_id uuid NOT NULL,
    connection_id uuid NOT NULL,
    updated_by uuid NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY public.project_build_connections ALTER COLUMN project_id SET (pg_attver=52340712);
ALTER TABLE ONLY public.project_build_connections ALTER COLUMN connection_id SET (pg_attver=52340712);
ALTER TABLE ONLY public.project_build_connections ALTER COLUMN updated_by SET (pg_attver=52340712);
ALTER TABLE ONLY public.project_build_connections ALTER COLUMN updated_at SET (pg_attver=52340712);

--
-- Name: project_dependency_preparations; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.project_dependency_preparations (
    project_id uuid NOT NULL,
    repository_id text NOT NULL,
    platform text NOT NULL,
    workspace text NOT NULL,
    ecosystem text NOT NULL,
    fingerprint text NOT NULL,
    source_commit text NOT NULL,
    request jsonb NOT NULL,
    build_id text NOT NULL,
    status jsonb DEFAULT '{}'::jsonb NOT NULL,
    retry_requested boolean DEFAULT false NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY public.project_dependency_preparations ALTER COLUMN project_id SET (pg_attver=51631304);
ALTER TABLE ONLY public.project_dependency_preparations ALTER COLUMN repository_id SET (pg_attver=51631304);
ALTER TABLE ONLY public.project_dependency_preparations ALTER COLUMN platform SET (pg_attver=51631304);
ALTER TABLE ONLY public.project_dependency_preparations ALTER COLUMN workspace SET (pg_attver=51631304);
ALTER TABLE ONLY public.project_dependency_preparations ALTER COLUMN ecosystem SET (pg_attver=51631304);
ALTER TABLE ONLY public.project_dependency_preparations ALTER COLUMN fingerprint SET (pg_attver=51631304);
ALTER TABLE ONLY public.project_dependency_preparations ALTER COLUMN source_commit SET (pg_attver=51631304);
ALTER TABLE ONLY public.project_dependency_preparations ALTER COLUMN request SET (pg_attver=51631304);
ALTER TABLE ONLY public.project_dependency_preparations ALTER COLUMN build_id SET (pg_attver=51631304);
ALTER TABLE ONLY public.project_dependency_preparations ALTER COLUMN status SET (pg_attver=51631304);
ALTER TABLE ONLY public.project_dependency_preparations ALTER COLUMN retry_requested SET (pg_attver=51631304);
ALTER TABLE ONLY public.project_dependency_preparations ALTER COLUMN updated_at SET (pg_attver=51631304);

--
-- Name: project_repositories; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.project_repositories (
    project_id uuid NOT NULL,
    org_id uuid NOT NULL,
    installation_id bigint NOT NULL,
    repository_id bigint NOT NULL,
    full_name text NOT NULL,
    default_branch text NOT NULL,
    added_by uuid,
    added_at timestamp with time zone DEFAULT now() NOT NULL,
    base_branch text,
    CONSTRAINT project_repositories_default_branch_check CHECK (((length(default_branch) >= 1) AND (length(default_branch) <= 255))),
    CONSTRAINT project_repositories_full_name_check CHECK ((full_name ~ '^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$'::text))
);
ALTER TABLE ONLY public.project_repositories ALTER COLUMN project_id SET (pg_attver=49994824);
ALTER TABLE ONLY public.project_repositories ALTER COLUMN org_id SET (pg_attver=49994824);
ALTER TABLE ONLY public.project_repositories ALTER COLUMN installation_id SET (pg_attver=49994824);
ALTER TABLE ONLY public.project_repositories ALTER COLUMN repository_id SET (pg_attver=49994824);
ALTER TABLE ONLY public.project_repositories ALTER COLUMN full_name SET (pg_attver=49994824);
ALTER TABLE ONLY public.project_repositories ALTER COLUMN default_branch SET (pg_attver=49994824);
ALTER TABLE ONLY public.project_repositories ALTER COLUMN added_by SET (pg_attver=49994824);
ALTER TABLE ONLY public.project_repositories ALTER COLUMN added_at SET (pg_attver=49994824);
ALTER TABLE ONLY public.project_repositories ALTER COLUMN base_branch SET (pg_attver=50781568);

--
-- Name: project_snapshot_trials; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.project_snapshot_trials (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    project_id uuid NOT NULL,
    runtime text NOT NULL,
    repository_id text,
    source_commit text NOT NULL,
    recipe_source text NOT NULL,
    recipe_sha256 text,
    recipe bytea,
    status text DEFAULT 'requested'::text NOT NULL,
    log_tail text,
    sources jsonb,
    requested_by uuid,
    thread_id uuid,
    requested_at timestamp with time zone DEFAULT now() NOT NULL,
    started_at timestamp with time zone,
    attempts bigint DEFAULT 0 NOT NULL,
    finished_at timestamp with time zone,
    CONSTRAINT project_snapshot_trials_log_tail_check CHECK ((length(log_tail) <= 16384)),
    CONSTRAINT project_snapshot_trials_recipe CHECK ((((recipe_source = 'upload'::text) = (recipe IS NOT NULL)) AND ((recipe IS NULL) OR (recipe_sha256 IS NOT NULL)))),
    CONSTRAINT project_snapshot_trials_recipe_check CHECK ((octet_length(recipe) <= 65536)),
    CONSTRAINT project_snapshot_trials_recipe_sha256_check CHECK ((recipe_sha256 ~ '^[0-9a-f]{64}$'::text)),
    CONSTRAINT project_snapshot_trials_recipe_source_check CHECK ((recipe_source = ANY (ARRAY['repo'::text, 'upload'::text]))),
    CONSTRAINT project_snapshot_trials_repository_id_check CHECK (((length(repository_id) >= 1) AND (length(repository_id) <= 64))),
    CONSTRAINT project_snapshot_trials_runtime_check CHECK ((runtime = ANY (ARRAY['standard'::text, 'docker'::text]))),
    CONSTRAINT project_snapshot_trials_source_commit_check CHECK ((source_commit ~ '^([0-9a-f]{40}|[0-9a-f]{64})$'::text)),
    CONSTRAINT project_snapshot_trials_sources_check CHECK ((jsonb_typeof(sources) = 'array'::text)),
    CONSTRAINT project_snapshot_trials_status_check CHECK ((status = ANY (ARRAY['requested'::text, 'building'::text, 'passed'::text, 'failed'::text])))
);
ALTER TABLE ONLY public.project_snapshot_trials ALTER COLUMN id SET (pg_attver=51403296);
ALTER TABLE ONLY public.project_snapshot_trials ALTER COLUMN project_id SET (pg_attver=51403296);
ALTER TABLE ONLY public.project_snapshot_trials ALTER COLUMN runtime SET (pg_attver=51403296);
ALTER TABLE ONLY public.project_snapshot_trials ALTER COLUMN repository_id SET (pg_attver=51403296);
ALTER TABLE ONLY public.project_snapshot_trials ALTER COLUMN source_commit SET (pg_attver=51403296);
ALTER TABLE ONLY public.project_snapshot_trials ALTER COLUMN recipe_source SET (pg_attver=51403296);
ALTER TABLE ONLY public.project_snapshot_trials ALTER COLUMN recipe_sha256 SET (pg_attver=51403296);
ALTER TABLE ONLY public.project_snapshot_trials ALTER COLUMN recipe SET (pg_attver=51403296);
ALTER TABLE ONLY public.project_snapshot_trials ALTER COLUMN status SET (pg_attver=51403296);
ALTER TABLE ONLY public.project_snapshot_trials ALTER COLUMN log_tail SET (pg_attver=51403296);
ALTER TABLE ONLY public.project_snapshot_trials ALTER COLUMN sources SET (pg_attver=51403296);
ALTER TABLE ONLY public.project_snapshot_trials ALTER COLUMN requested_by SET (pg_attver=51403296);
ALTER TABLE ONLY public.project_snapshot_trials ALTER COLUMN thread_id SET (pg_attver=51403296);
ALTER TABLE ONLY public.project_snapshot_trials ALTER COLUMN requested_at SET (pg_attver=51403296);
ALTER TABLE ONLY public.project_snapshot_trials ALTER COLUMN started_at SET (pg_attver=51403296);
ALTER TABLE ONLY public.project_snapshot_trials ALTER COLUMN attempts SET (pg_attver=51403296);
ALTER TABLE ONLY public.project_snapshot_trials ALTER COLUMN finished_at SET (pg_attver=51403296);

--
-- Name: project_snapshots; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.project_snapshots (
    project_id uuid NOT NULL,
    runtime text NOT NULL,
    current_image text,
    current_base_image text,
    current_fingerprint text,
    current_source_commit text,
    current_ready_at timestamp with time zone,
    build_status text NOT NULL,
    build_trigger text NOT NULL,
    build_requested_by uuid,
    build_requested_at timestamp with time zone DEFAULT now() NOT NULL,
    build_fingerprint text,
    build_source_commit text,
    build_log_tail text,
    build_started_at timestamp with time zone,
    build_finished_at timestamp with time zone,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    build_sources jsonb,
    current_sources jsonb,
    build_image text,
    build_base_image text,
    CONSTRAINT project_snapshots_build_base_image_check CHECK ((length(build_base_image) <= 512)),
    CONSTRAINT project_snapshots_build_image_check CHECK ((length(build_image) <= 512)),
    CONSTRAINT project_snapshots_build_log_tail_check CHECK ((length(build_log_tail) <= 16384)),
    CONSTRAINT project_snapshots_build_sources_check CHECK ((jsonb_typeof(build_sources) = 'array'::text)),
    CONSTRAINT project_snapshots_build_status_check CHECK ((build_status = ANY (ARRAY['requested'::text, 'building'::text, 'ready'::text, 'failed'::text]))),
    CONSTRAINT project_snapshots_build_trigger_check CHECK ((build_trigger = ANY (ARRAY['manual'::text, 'source'::text, 'base'::text]))),
    CONSTRAINT project_snapshots_current_base_image_check CHECK ((length(current_base_image) <= 512)),
    CONSTRAINT project_snapshots_current_complete CHECK ((((current_image IS NULL) = (current_base_image IS NULL)) AND ((current_image IS NULL) = (current_fingerprint IS NULL)) AND ((current_image IS NULL) = (current_source_commit IS NULL)) AND ((current_image IS NULL) = (current_ready_at IS NULL)))),
    CONSTRAINT project_snapshots_current_image_check CHECK ((length(current_image) <= 512)),
    CONSTRAINT project_snapshots_current_sources_check CHECK ((jsonb_typeof(current_sources) = 'array'::text)),
    CONSTRAINT project_snapshots_runtime_check CHECK ((runtime = ANY (ARRAY['standard'::text, 'docker'::text])))
);
ALTER TABLE ONLY public.project_snapshots ALTER COLUMN project_id SET (pg_attver=51356496);
ALTER TABLE ONLY public.project_snapshots ALTER COLUMN runtime SET (pg_attver=51356496);
ALTER TABLE ONLY public.project_snapshots ALTER COLUMN current_image SET (pg_attver=51356496);
ALTER TABLE ONLY public.project_snapshots ALTER COLUMN current_base_image SET (pg_attver=51356496);
ALTER TABLE ONLY public.project_snapshots ALTER COLUMN current_fingerprint SET (pg_attver=51356496);
ALTER TABLE ONLY public.project_snapshots ALTER COLUMN current_source_commit SET (pg_attver=51356496);
ALTER TABLE ONLY public.project_snapshots ALTER COLUMN current_ready_at SET (pg_attver=51356496);
ALTER TABLE ONLY public.project_snapshots ALTER COLUMN build_status SET (pg_attver=51356496);
ALTER TABLE ONLY public.project_snapshots ALTER COLUMN build_trigger SET (pg_attver=51356496);
ALTER TABLE ONLY public.project_snapshots ALTER COLUMN build_requested_by SET (pg_attver=51356496);
ALTER TABLE ONLY public.project_snapshots ALTER COLUMN build_requested_at SET (pg_attver=51356496);
ALTER TABLE ONLY public.project_snapshots ALTER COLUMN build_fingerprint SET (pg_attver=51356496);
ALTER TABLE ONLY public.project_snapshots ALTER COLUMN build_source_commit SET (pg_attver=51356496);
ALTER TABLE ONLY public.project_snapshots ALTER COLUMN build_log_tail SET (pg_attver=51356496);
ALTER TABLE ONLY public.project_snapshots ALTER COLUMN build_started_at SET (pg_attver=51356496);
ALTER TABLE ONLY public.project_snapshots ALTER COLUMN build_finished_at SET (pg_attver=51356496);
ALTER TABLE ONLY public.project_snapshots ALTER COLUMN updated_at SET (pg_attver=51356496);
ALTER TABLE ONLY public.project_snapshots ALTER COLUMN build_sources SET (pg_attver=51463016);
ALTER TABLE ONLY public.project_snapshots ALTER COLUMN current_sources SET (pg_attver=51463464);
ALTER TABLE ONLY public.project_snapshots ALTER COLUMN build_image SET (pg_attver=51463912);
ALTER TABLE ONLY public.project_snapshots ALTER COLUMN build_base_image SET (pg_attver=51464352);

--
-- Name: project_telemetry_scopes; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.project_telemetry_scopes (
    project_id uuid NOT NULL,
    backend_tenant_id text NOT NULL,
    backend_project_id text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY public.project_telemetry_scopes ALTER COLUMN project_id SET (pg_attver=52771680);
ALTER TABLE ONLY public.project_telemetry_scopes ALTER COLUMN backend_tenant_id SET (pg_attver=52771680);
ALTER TABLE ONLY public.project_telemetry_scopes ALTER COLUMN backend_project_id SET (pg_attver=52771680);
ALTER TABLE ONLY public.project_telemetry_scopes ALTER COLUMN created_at SET (pg_attver=52771680);

--
-- Name: project_variables; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.project_variables (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    project_id uuid NOT NULL,
    environment text DEFAULT ''::text NOT NULL,
    name text NOT NULL,
    kind text NOT NULL,
    value text,
    secret_reference text,
    consumers text[] DEFAULT '{}'::text[] NOT NULL,
    revision bigint DEFAULT 1 NOT NULL,
    updated_by uuid,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT project_variables_check CHECK ((((kind = 'variable'::text) AND (value IS NOT NULL) AND (octet_length(value) <= 65536) AND (secret_reference IS NULL)) OR ((kind = 'secret'::text) AND (value IS NULL) AND (secret_reference IS NOT NULL) AND ((length(secret_reference) >= 1) AND (length(secret_reference) <= 256))))),
    CONSTRAINT project_variables_consumers_check CHECK ((consumers <@ ARRAY['delivery'::text, 'build'::text, 'publication'::text, 'deployment'::text])),
    CONSTRAINT project_variables_environment_check CHECK ((length(environment) <= 128)),
    CONSTRAINT project_variables_kind_check CHECK ((kind = ANY (ARRAY['variable'::text, 'secret'::text]))),
    CONSTRAINT project_variables_name_check CHECK ((name ~ '^[A-Z_][A-Z0-9_]{0,127}$'::text)),
    CONSTRAINT project_variables_revision_check CHECK ((revision > 0))
);
ALTER TABLE ONLY public.project_variables ALTER COLUMN id SET (pg_attver=50735056);
ALTER TABLE ONLY public.project_variables ALTER COLUMN project_id SET (pg_attver=50735056);
ALTER TABLE ONLY public.project_variables ALTER COLUMN environment SET (pg_attver=50735056);
ALTER TABLE ONLY public.project_variables ALTER COLUMN name SET (pg_attver=50735056);
ALTER TABLE ONLY public.project_variables ALTER COLUMN kind SET (pg_attver=50735056);
ALTER TABLE ONLY public.project_variables ALTER COLUMN value SET (pg_attver=50735056);
ALTER TABLE ONLY public.project_variables ALTER COLUMN secret_reference SET (pg_attver=50735056);
ALTER TABLE ONLY public.project_variables ALTER COLUMN consumers SET (pg_attver=50735056);
ALTER TABLE ONLY public.project_variables ALTER COLUMN revision SET (pg_attver=50735056);
ALTER TABLE ONLY public.project_variables ALTER COLUMN updated_by SET (pg_attver=50735056);
ALTER TABLE ONLY public.project_variables ALTER COLUMN updated_at SET (pg_attver=50735056);

--
-- Name: projects; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.projects (
    id uuid NOT NULL,
    org_id uuid NOT NULL,
    unit_id uuid,
    name text NOT NULL,
    slug text NOT NULL,
    backend_tenant_id text,
    backend_project_id text,
    delivery_variable_environment text DEFAULT ''::text NOT NULL,
    delivery_variable_revision bigint DEFAULT 1 NOT NULL,
    archived_at timestamp with time zone,
    preview_links boolean DEFAULT false NOT NULL,
    delivery_docker text DEFAULT 'automatic'::text NOT NULL,
    delivery_size text DEFAULT 'standard'::text NOT NULL,
    delivery_largest_size text DEFAULT 'large'::text NOT NULL,
    CONSTRAINT projects_connection_pair CHECK ((((backend_tenant_id IS NULL) AND (backend_project_id IS NULL)) OR ((backend_tenant_id IS NOT NULL) AND (length(TRIM(BOTH FROM backend_tenant_id)) > 0) AND (backend_project_id IS NOT NULL) AND (length(TRIM(BOTH FROM backend_project_id)) > 0))))
);
ALTER TABLE ONLY public.projects ALTER COLUMN id SET (pg_attver=45682952);
ALTER TABLE ONLY public.projects ALTER COLUMN org_id SET (pg_attver=45682952);
ALTER TABLE ONLY public.projects ALTER COLUMN unit_id SET (pg_attver=45682952);
ALTER TABLE ONLY public.projects ALTER COLUMN name SET (pg_attver=45682952);
ALTER TABLE ONLY public.projects ALTER COLUMN slug SET (pg_attver=45682952);
ALTER TABLE ONLY public.projects ALTER COLUMN backend_tenant_id SET (pg_attver=45682952);
ALTER TABLE ONLY public.projects ALTER COLUMN backend_project_id SET (pg_attver=45682952);
ALTER TABLE ONLY public.projects ALTER COLUMN delivery_variable_environment SET (pg_attver=50785768);
ALTER TABLE ONLY public.projects ALTER COLUMN delivery_variable_revision SET (pg_attver=50787048);
ALTER TABLE ONLY public.projects ALTER COLUMN archived_at SET (pg_attver=51800312);
ALTER TABLE ONLY public.projects ALTER COLUMN preview_links SET (pg_attver=52408712);
ALTER TABLE ONLY public.projects ALTER COLUMN delivery_docker SET (pg_attver=54235424);
ALTER TABLE ONLY public.projects ALTER COLUMN delivery_size SET (pg_attver=54236744);
ALTER TABLE ONLY public.projects ALTER COLUMN delivery_largest_size SET (pg_attver=54238048);

--
-- Name: provider_connections; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.provider_connections (
    id uuid NOT NULL,
    tenant_id text NOT NULL,
    library_id text NOT NULL,
    method text NOT NULL,
    slot text NOT NULL,
    scope text NOT NULL,
    owner_user_id uuid,
    org_id uuid,
    created_by uuid,
    label text NOT NULL,
    provider_name text NOT NULL,
    profile_name text NOT NULL,
    public_config jsonb DEFAULT '{}'::jsonb NOT NULL,
    state text DEFAULT 'pending'::text NOT NULL,
    selected boolean DEFAULT false NOT NULL,
    revision bigint DEFAULT 1 NOT NULL,
    legacy_kind text,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    secret_reference text,
    CONSTRAINT provider_connections_check CHECK ((((scope = 'personal'::text) AND (owner_user_id IS NOT NULL) AND (org_id IS NULL)) OR ((scope = 'instance'::text) AND (owner_user_id IS NULL) AND (org_id IS NULL)) OR ((scope = 'organization'::text) AND (owner_user_id IS NULL) AND (org_id IS NOT NULL)))),
    CONSTRAINT provider_connections_check1 CHECK (((NOT selected) OR (state = 'active'::text))),
    CONSTRAINT provider_connections_label_check CHECK (((length(label) >= 1) AND (length(label) <= 120))),
    CONSTRAINT provider_connections_scope_check CHECK ((scope = ANY (ARRAY['personal'::text, 'instance'::text, 'organization'::text]))),
    CONSTRAINT provider_connections_state_check CHECK ((state = ANY (ARRAY['pending'::text, 'active'::text, 'error'::text, 'revoking'::text, 'revoked'::text])))
);
ALTER TABLE ONLY public.provider_connections ALTER COLUMN id SET (pg_attver=50164504);
ALTER TABLE ONLY public.provider_connections ALTER COLUMN tenant_id SET (pg_attver=50164504);
ALTER TABLE ONLY public.provider_connections ALTER COLUMN library_id SET (pg_attver=50164504);
ALTER TABLE ONLY public.provider_connections ALTER COLUMN method SET (pg_attver=50164504);
ALTER TABLE ONLY public.provider_connections ALTER COLUMN slot SET (pg_attver=50164504);
ALTER TABLE ONLY public.provider_connections ALTER COLUMN scope SET (pg_attver=50164504);
ALTER TABLE ONLY public.provider_connections ALTER COLUMN owner_user_id SET (pg_attver=50164504);
ALTER TABLE ONLY public.provider_connections ALTER COLUMN org_id SET (pg_attver=50164504);
ALTER TABLE ONLY public.provider_connections ALTER COLUMN created_by SET (pg_attver=50164504);
ALTER TABLE ONLY public.provider_connections ALTER COLUMN label SET (pg_attver=50164504);
ALTER TABLE ONLY public.provider_connections ALTER COLUMN provider_name SET (pg_attver=50164504);
ALTER TABLE ONLY public.provider_connections ALTER COLUMN profile_name SET (pg_attver=50164504);
ALTER TABLE ONLY public.provider_connections ALTER COLUMN public_config SET (pg_attver=50164504);
ALTER TABLE ONLY public.provider_connections ALTER COLUMN state SET (pg_attver=50164504);
ALTER TABLE ONLY public.provider_connections ALTER COLUMN selected SET (pg_attver=50164504);
ALTER TABLE ONLY public.provider_connections ALTER COLUMN revision SET (pg_attver=50164504);
ALTER TABLE ONLY public.provider_connections ALTER COLUMN legacy_kind SET (pg_attver=50164504);
ALTER TABLE ONLY public.provider_connections ALTER COLUMN created_at SET (pg_attver=50164504);
ALTER TABLE ONLY public.provider_connections ALTER COLUMN updated_at SET (pg_attver=50164504);
ALTER TABLE ONLY public.provider_connections ALTER COLUMN secret_reference SET (pg_attver=52338520);

--
-- Name: provider_model_calls; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.provider_model_calls (
    id uuid NOT NULL,
    tenant_id text NOT NULL,
    org_id uuid NOT NULL,
    actor_id uuid NOT NULL,
    conversation_id uuid NOT NULL,
    session_id text NOT NULL,
    scope jsonb NOT NULL,
    connection_id uuid NOT NULL,
    connection_revision bigint NOT NULL,
    budget_id uuid NOT NULL,
    aggregate_budget_id uuid NOT NULL,
    provider text NOT NULL,
    model_id text NOT NULL,
    request_hash text NOT NULL,
    input_bytes bigint NOT NULL,
    output_reserved bigint NOT NULL,
    max_output_tokens bigint NOT NULL,
    receipt jsonb,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT provider_model_calls_connection_revision_check CHECK ((connection_revision > 0)),
    CONSTRAINT provider_model_calls_input_bytes_check CHECK ((input_bytes >= 0)),
    CONSTRAINT provider_model_calls_max_output_tokens_check CHECK ((max_output_tokens > 0)),
    CONSTRAINT provider_model_calls_output_reserved_check CHECK ((output_reserved > 0)),
    CONSTRAINT provider_model_calls_request_hash_check CHECK ((length(request_hash) = 64)),
    CONSTRAINT provider_model_calls_session_id_check CHECK (((length(session_id) >= 1) AND (length(session_id) <= 256)))
);
ALTER TABLE ONLY public.provider_model_calls ALTER COLUMN id SET (pg_attver=50294480);
ALTER TABLE ONLY public.provider_model_calls ALTER COLUMN tenant_id SET (pg_attver=50294480);
ALTER TABLE ONLY public.provider_model_calls ALTER COLUMN org_id SET (pg_attver=50294480);
ALTER TABLE ONLY public.provider_model_calls ALTER COLUMN actor_id SET (pg_attver=50294480);
ALTER TABLE ONLY public.provider_model_calls ALTER COLUMN conversation_id SET (pg_attver=50294480);
ALTER TABLE ONLY public.provider_model_calls ALTER COLUMN session_id SET (pg_attver=50294480);
ALTER TABLE ONLY public.provider_model_calls ALTER COLUMN scope SET (pg_attver=50294480);
ALTER TABLE ONLY public.provider_model_calls ALTER COLUMN connection_id SET (pg_attver=50294480);
ALTER TABLE ONLY public.provider_model_calls ALTER COLUMN connection_revision SET (pg_attver=50294480);
ALTER TABLE ONLY public.provider_model_calls ALTER COLUMN budget_id SET (pg_attver=50294480);
ALTER TABLE ONLY public.provider_model_calls ALTER COLUMN aggregate_budget_id SET (pg_attver=50294480);
ALTER TABLE ONLY public.provider_model_calls ALTER COLUMN provider SET (pg_attver=50294480);
ALTER TABLE ONLY public.provider_model_calls ALTER COLUMN model_id SET (pg_attver=50294480);
ALTER TABLE ONLY public.provider_model_calls ALTER COLUMN request_hash SET (pg_attver=50294480);
ALTER TABLE ONLY public.provider_model_calls ALTER COLUMN input_bytes SET (pg_attver=50294480);
ALTER TABLE ONLY public.provider_model_calls ALTER COLUMN output_reserved SET (pg_attver=50294480);
ALTER TABLE ONLY public.provider_model_calls ALTER COLUMN max_output_tokens SET (pg_attver=50294480);
ALTER TABLE ONLY public.provider_model_calls ALTER COLUMN receipt SET (pg_attver=50294480);
ALTER TABLE ONLY public.provider_model_calls ALTER COLUMN created_at SET (pg_attver=50294480);

--
-- Name: provider_model_defaults; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.provider_model_defaults (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    tenant_id text NOT NULL,
    scope text NOT NULL,
    owner_user_id uuid,
    role text NOT NULL,
    connection_id uuid,
    model_id text NOT NULL,
    updated_by uuid NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT provider_model_defaults_check CHECK ((((scope = 'personal'::text) AND (owner_user_id IS NOT NULL)) OR ((scope = 'instance'::text) AND (owner_user_id IS NULL)))),
    CONSTRAINT provider_model_defaults_model_id_check CHECK (((length(model_id) >= 1) AND (length(model_id) <= 256))),
    CONSTRAINT provider_model_defaults_scope_check CHECK ((scope = ANY (ARRAY['personal'::text, 'instance'::text]))),
    CONSTRAINT provider_model_defaults_tenant_id_check CHECK (((length(tenant_id) >= 1) AND (length(tenant_id) <= 128)))
);
ALTER TABLE ONLY public.provider_model_defaults ALTER COLUMN id SET (pg_attver=50240960);
ALTER TABLE ONLY public.provider_model_defaults ALTER COLUMN tenant_id SET (pg_attver=50240960);
ALTER TABLE ONLY public.provider_model_defaults ALTER COLUMN scope SET (pg_attver=50240960);
ALTER TABLE ONLY public.provider_model_defaults ALTER COLUMN owner_user_id SET (pg_attver=50240960);
ALTER TABLE ONLY public.provider_model_defaults ALTER COLUMN role SET (pg_attver=50240960);
ALTER TABLE ONLY public.provider_model_defaults ALTER COLUMN connection_id SET (pg_attver=50240960);
ALTER TABLE ONLY public.provider_model_defaults ALTER COLUMN model_id SET (pg_attver=50240960);
ALTER TABLE ONLY public.provider_model_defaults ALTER COLUMN updated_by SET (pg_attver=50240960);
ALTER TABLE ONLY public.provider_model_defaults ALTER COLUMN updated_at SET (pg_attver=50240960);

--
-- Name: provider_model_reasoning; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.provider_model_reasoning (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    tenant_id text NOT NULL,
    scope text NOT NULL,
    owner_user_id uuid,
    role text NOT NULL,
    effort text NOT NULL,
    updated_by uuid NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT provider_model_reasoning_check CHECK ((((scope = 'personal'::text) AND (owner_user_id IS NOT NULL)) OR ((scope = 'instance'::text) AND (owner_user_id IS NULL)))),
    CONSTRAINT provider_model_reasoning_effort_check CHECK ((effort = ANY (ARRAY['none'::text, 'minimal'::text, 'low'::text, 'medium'::text, 'high'::text, 'xhigh'::text, 'max'::text]))),
    CONSTRAINT provider_model_reasoning_role_check CHECK ((role = 'discovery'::text)),
    CONSTRAINT provider_model_reasoning_scope_check CHECK ((scope = ANY (ARRAY['personal'::text, 'instance'::text]))),
    CONSTRAINT provider_model_reasoning_tenant_id_check CHECK (((length(tenant_id) >= 1) AND (length(tenant_id) <= 128)))
);
ALTER TABLE ONLY public.provider_model_reasoning ALTER COLUMN id SET (pg_attver=52412024);
ALTER TABLE ONLY public.provider_model_reasoning ALTER COLUMN tenant_id SET (pg_attver=52412024);
ALTER TABLE ONLY public.provider_model_reasoning ALTER COLUMN scope SET (pg_attver=52412024);
ALTER TABLE ONLY public.provider_model_reasoning ALTER COLUMN owner_user_id SET (pg_attver=52412024);
ALTER TABLE ONLY public.provider_model_reasoning ALTER COLUMN role SET (pg_attver=52412024);
ALTER TABLE ONLY public.provider_model_reasoning ALTER COLUMN effort SET (pg_attver=52412024);
ALTER TABLE ONLY public.provider_model_reasoning ALTER COLUMN updated_by SET (pg_attver=52412024);
ALTER TABLE ONLY public.provider_model_reasoning ALTER COLUMN updated_at SET (pg_attver=52412024);

--
-- Name: release_holds; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.release_holds (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    org_id uuid NOT NULL,
    project_id uuid NOT NULL,
    thread_id uuid NOT NULL,
    backend_tenant_id text NOT NULL,
    backend_project_id text NOT NULL,
    target jsonb NOT NULL,
    cause jsonb NOT NULL,
    holder_id uuid NOT NULL,
    reason text NOT NULL,
    placed_at timestamp with time zone DEFAULT now() NOT NULL,
    renewed_at timestamp with time zone,
    expires_at timestamp with time zone NOT NULL,
    ended_at timestamp with time zone,
    ended_by uuid,
    end_reason text,
    operation_id text NOT NULL,
    CONSTRAINT release_holds_backend_project_id_check CHECK (((char_length(backend_project_id) >= 1) AND (char_length(backend_project_id) <= 128))),
    CONSTRAINT release_holds_backend_tenant_id_check CHECK (((char_length(backend_tenant_id) >= 1) AND (char_length(backend_tenant_id) <= 128))),
    CONSTRAINT release_holds_cause_check CHECK (((cause ->> 'kind'::text) = ANY (ARRAY['thread'::text, 'check'::text]))),
    CONSTRAINT release_holds_check CHECK (((ended_at IS NULL) = (end_reason IS NULL))),
    CONSTRAINT release_holds_end_reason_check CHECK ((end_reason = ANY (ARRAY['lifted'::text, 'resolved'::text, 'expired'::text]))),
    CONSTRAINT release_holds_operation_id_check CHECK (((char_length(operation_id) >= 1) AND (char_length(operation_id) <= 300))),
    CONSTRAINT release_holds_reason_check CHECK (((char_length(reason) >= 1) AND (char_length(reason) <= 1000))),
    CONSTRAINT release_holds_target_check CHECK (((target ->> 'kind'::text) = ANY (ARRAY['track'::text, 'release'::text, 'rollout'::text])))
);
ALTER TABLE ONLY public.release_holds ALTER COLUMN id SET (pg_attver=54998176);
ALTER TABLE ONLY public.release_holds ALTER COLUMN org_id SET (pg_attver=54998176);
ALTER TABLE ONLY public.release_holds ALTER COLUMN project_id SET (pg_attver=54998176);
ALTER TABLE ONLY public.release_holds ALTER COLUMN thread_id SET (pg_attver=54998176);
ALTER TABLE ONLY public.release_holds ALTER COLUMN backend_tenant_id SET (pg_attver=54998176);
ALTER TABLE ONLY public.release_holds ALTER COLUMN backend_project_id SET (pg_attver=54998176);
ALTER TABLE ONLY public.release_holds ALTER COLUMN target SET (pg_attver=54998176);
ALTER TABLE ONLY public.release_holds ALTER COLUMN cause SET (pg_attver=54998176);
ALTER TABLE ONLY public.release_holds ALTER COLUMN holder_id SET (pg_attver=54998176);
ALTER TABLE ONLY public.release_holds ALTER COLUMN reason SET (pg_attver=54998176);
ALTER TABLE ONLY public.release_holds ALTER COLUMN placed_at SET (pg_attver=54998176);
ALTER TABLE ONLY public.release_holds ALTER COLUMN renewed_at SET (pg_attver=54998176);
ALTER TABLE ONLY public.release_holds ALTER COLUMN expires_at SET (pg_attver=54998176);
ALTER TABLE ONLY public.release_holds ALTER COLUMN ended_at SET (pg_attver=54998176);
ALTER TABLE ONLY public.release_holds ALTER COLUMN ended_by SET (pg_attver=54998176);
ALTER TABLE ONLY public.release_holds ALTER COLUMN end_reason SET (pg_attver=54998176);
ALTER TABLE ONLY public.release_holds ALTER COLUMN operation_id SET (pg_attver=54998176);

--
-- Name: resources; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.resources (
    id uuid NOT NULL,
    org_id uuid NOT NULL,
    project_id uuid,
    parent_id uuid,
    kind text NOT NULL,
    private boolean DEFAULT false NOT NULL,
    creator_id uuid NOT NULL,
    data jsonb DEFAULT '{}'::jsonb NOT NULL,
    version bigint DEFAULT 1 NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT resources_check CHECK (((parent_id IS NULL) OR (parent_id <> id))),
    CONSTRAINT resources_registered_kind CHECK ((kind = ANY (ARRAY['organization'::text, 'business_unit'::text, 'project'::text, 'thread'::text, 'document'::text, 'conversation'::text, 'attachment'::text, 'run'::text, 'preview'::text, 'release'::text, 'finding'::text, 'knowledge'::text, 'goal'::text, 'initiative'::text, 'measure'::text, 'memory'::text, 'skill'::text, 'sandbox'::text])))
);
ALTER TABLE ONLY public.resources ALTER COLUMN id SET (pg_attver=45705032);
ALTER TABLE ONLY public.resources ALTER COLUMN org_id SET (pg_attver=45705032);
ALTER TABLE ONLY public.resources ALTER COLUMN project_id SET (pg_attver=45705032);
ALTER TABLE ONLY public.resources ALTER COLUMN parent_id SET (pg_attver=45705032);
ALTER TABLE ONLY public.resources ALTER COLUMN kind SET (pg_attver=45705032);
ALTER TABLE ONLY public.resources ALTER COLUMN private SET (pg_attver=45705032);
ALTER TABLE ONLY public.resources ALTER COLUMN creator_id SET (pg_attver=45705032);
ALTER TABLE ONLY public.resources ALTER COLUMN data SET (pg_attver=45705032);
ALTER TABLE ONLY public.resources ALTER COLUMN version SET (pg_attver=45705032);
ALTER TABLE ONLY public.resources ALTER COLUMN created_at SET (pg_attver=45705032);
ALTER TABLE ONLY public.resources ALTER COLUMN updated_at SET (pg_attver=45705032);

--
-- Name: sandbox_access_bindings; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.sandbox_access_bindings (
    tenant_id text NOT NULL,
    sandbox_ref text NOT NULL,
    org_id uuid NOT NULL,
    project_id uuid,
    conversation_id uuid NOT NULL,
    resource_id uuid NOT NULL,
    creation_operation uuid NOT NULL
);
ALTER TABLE ONLY public.sandbox_access_bindings ALTER COLUMN tenant_id SET (pg_attver=46133096);
ALTER TABLE ONLY public.sandbox_access_bindings ALTER COLUMN sandbox_ref SET (pg_attver=46133096);
ALTER TABLE ONLY public.sandbox_access_bindings ALTER COLUMN org_id SET (pg_attver=46133096);
ALTER TABLE ONLY public.sandbox_access_bindings ALTER COLUMN project_id SET (pg_attver=46133096);
ALTER TABLE ONLY public.sandbox_access_bindings ALTER COLUMN conversation_id SET (pg_attver=46133096);
ALTER TABLE ONLY public.sandbox_access_bindings ALTER COLUMN resource_id SET (pg_attver=46133096);
ALTER TABLE ONLY public.sandbox_access_bindings ALTER COLUMN creation_operation SET (pg_attver=46133096);

--
-- Name: signals_discovery_cursors; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.signals_discovery_cursors (
    project_id uuid NOT NULL,
    grant_id uuid NOT NULL,
    enabled_at timestamp with time zone DEFAULT now() NOT NULL,
    cursor text DEFAULT ''::text NOT NULL
);
ALTER TABLE ONLY public.signals_discovery_cursors ALTER COLUMN project_id SET (pg_attver=51687944);
ALTER TABLE ONLY public.signals_discovery_cursors ALTER COLUMN grant_id SET (pg_attver=51687944);
ALTER TABLE ONLY public.signals_discovery_cursors ALTER COLUMN enabled_at SET (pg_attver=51687944);
ALTER TABLE ONLY public.signals_discovery_cursors ALTER COLUMN cursor SET (pg_attver=51687944);

--
-- Name: signals_discovery_jobs; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.signals_discovery_jobs (
    id uuid NOT NULL,
    org_id uuid NOT NULL,
    project_id uuid NOT NULL,
    source_key text NOT NULL,
    kind text NOT NULL,
    incident_id uuid,
    title text NOT NULL,
    summary text DEFAULT ''::text NOT NULL,
    reference jsonb NOT NULL,
    analysis_input jsonb,
    state text DEFAULT 'pending'::text NOT NULL,
    grant_id uuid,
    conversation_id uuid,
    dispatched_at timestamp with time zone,
    start_actor_id uuid,
    thread_id uuid,
    next_attempt_at timestamp with time zone DEFAULT now() NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    analysis_outcome text,
    no_start_reason text,
    CONSTRAINT signals_discovery_jobs_analysis_outcome_check CHECK ((analysis_outcome = ANY (ARRAY['suggested'::text, 'insufficient_evidence'::text, 'failed'::text]))),
    CONSTRAINT signals_discovery_jobs_kind_check CHECK ((kind = ANY (ARRAY['incident'::text, 'feedback'::text, 'trace'::text, 'metric'::text]))),
    CONSTRAINT signals_discovery_jobs_state_check CHECK ((state = ANY (ARRAY['pending'::text, 'suggested'::text, 'insufficient_evidence'::text, 'thread_pending'::text, 'started'::text, 'failed'::text])))
);
ALTER TABLE ONLY public.signals_discovery_jobs ALTER COLUMN id SET (pg_attver=51706640);
ALTER TABLE ONLY public.signals_discovery_jobs ALTER COLUMN org_id SET (pg_attver=51706640);
ALTER TABLE ONLY public.signals_discovery_jobs ALTER COLUMN project_id SET (pg_attver=51706640);
ALTER TABLE ONLY public.signals_discovery_jobs ALTER COLUMN source_key SET (pg_attver=51706640);
ALTER TABLE ONLY public.signals_discovery_jobs ALTER COLUMN kind SET (pg_attver=51706640);
ALTER TABLE ONLY public.signals_discovery_jobs ALTER COLUMN incident_id SET (pg_attver=51706640);
ALTER TABLE ONLY public.signals_discovery_jobs ALTER COLUMN title SET (pg_attver=51706640);
ALTER TABLE ONLY public.signals_discovery_jobs ALTER COLUMN summary SET (pg_attver=51706640);
ALTER TABLE ONLY public.signals_discovery_jobs ALTER COLUMN reference SET (pg_attver=51706640);
ALTER TABLE ONLY public.signals_discovery_jobs ALTER COLUMN analysis_input SET (pg_attver=51706640);
ALTER TABLE ONLY public.signals_discovery_jobs ALTER COLUMN state SET (pg_attver=51706640);
ALTER TABLE ONLY public.signals_discovery_jobs ALTER COLUMN grant_id SET (pg_attver=51706640);
ALTER TABLE ONLY public.signals_discovery_jobs ALTER COLUMN conversation_id SET (pg_attver=51706640);
ALTER TABLE ONLY public.signals_discovery_jobs ALTER COLUMN dispatched_at SET (pg_attver=51706640);
ALTER TABLE ONLY public.signals_discovery_jobs ALTER COLUMN start_actor_id SET (pg_attver=51706640);
ALTER TABLE ONLY public.signals_discovery_jobs ALTER COLUMN thread_id SET (pg_attver=51706640);
ALTER TABLE ONLY public.signals_discovery_jobs ALTER COLUMN next_attempt_at SET (pg_attver=51706640);
ALTER TABLE ONLY public.signals_discovery_jobs ALTER COLUMN created_at SET (pg_attver=51706640);
ALTER TABLE ONLY public.signals_discovery_jobs ALTER COLUMN analysis_outcome SET (pg_attver=52757992);
ALTER TABLE ONLY public.signals_discovery_jobs ALTER COLUMN no_start_reason SET (pg_attver=54558128);

--
-- Name: signals_discovery_settings; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.signals_discovery_settings (
    project_id uuid NOT NULL,
    org_id uuid NOT NULL,
    grant_id uuid NOT NULL,
    updated_by uuid NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    start_work boolean DEFAULT false NOT NULL
);
ALTER TABLE ONLY public.signals_discovery_settings ALTER COLUMN project_id SET (pg_attver=52795040);
ALTER TABLE ONLY public.signals_discovery_settings ALTER COLUMN org_id SET (pg_attver=52795040);
ALTER TABLE ONLY public.signals_discovery_settings ALTER COLUMN grant_id SET (pg_attver=52795040);
ALTER TABLE ONLY public.signals_discovery_settings ALTER COLUMN updated_by SET (pg_attver=52795040);
ALTER TABLE ONLY public.signals_discovery_settings ALTER COLUMN updated_at SET (pg_attver=52795040);
ALTER TABLE ONLY public.signals_discovery_settings ALTER COLUMN start_work SET (pg_attver=52819416);

--
-- Name: slack_alignment_cards; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.slack_alignment_cards (
    id uuid NOT NULL,
    install_id uuid NOT NULL,
    project_id uuid NOT NULL,
    document_id uuid NOT NULL,
    asked_revision uuid NOT NULL,
    channel_id text NOT NULL,
    message_ts text,
    state text DEFAULT 'open'::text NOT NULL,
    detail jsonb DEFAULT '{}'::jsonb NOT NULL,
    attempts integer DEFAULT 0 NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT slack_alignment_cards_channel_id_check CHECK (((char_length(channel_id) >= 1) AND (char_length(channel_id) <= 256))),
    CONSTRAINT slack_alignment_cards_detail_check CHECK ((jsonb_typeof(detail) = 'object'::text)),
    CONSTRAINT slack_alignment_cards_message_ts_check CHECK (((message_ts IS NULL) OR (char_length(message_ts) <= 64))),
    CONSTRAINT slack_alignment_cards_state_check CHECK ((state = ANY (ARRAY['open'::text, 'settled'::text, 'closed'::text])))
);
ALTER TABLE ONLY public.slack_alignment_cards ALTER COLUMN id SET (pg_attver=55489120);
ALTER TABLE ONLY public.slack_alignment_cards ALTER COLUMN install_id SET (pg_attver=55489120);
ALTER TABLE ONLY public.slack_alignment_cards ALTER COLUMN project_id SET (pg_attver=55489120);
ALTER TABLE ONLY public.slack_alignment_cards ALTER COLUMN document_id SET (pg_attver=55489120);
ALTER TABLE ONLY public.slack_alignment_cards ALTER COLUMN asked_revision SET (pg_attver=55489120);
ALTER TABLE ONLY public.slack_alignment_cards ALTER COLUMN channel_id SET (pg_attver=55489120);
ALTER TABLE ONLY public.slack_alignment_cards ALTER COLUMN message_ts SET (pg_attver=55489120);
ALTER TABLE ONLY public.slack_alignment_cards ALTER COLUMN state SET (pg_attver=55489120);
ALTER TABLE ONLY public.slack_alignment_cards ALTER COLUMN detail SET (pg_attver=55489120);
ALTER TABLE ONLY public.slack_alignment_cards ALTER COLUMN attempts SET (pg_attver=55489120);
ALTER TABLE ONLY public.slack_alignment_cards ALTER COLUMN created_at SET (pg_attver=55489120);
ALTER TABLE ONLY public.slack_alignment_cards ALTER COLUMN updated_at SET (pg_attver=55489120);

--
-- Name: slack_alignment_project_channels; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.slack_alignment_project_channels (
    install_id uuid NOT NULL,
    project_id uuid NOT NULL,
    channel_id text,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT slack_alignment_project_channels_channel_id_check CHECK (((channel_id IS NULL) OR ((char_length(channel_id) >= 1) AND (char_length(channel_id) <= 256))))
);
ALTER TABLE ONLY public.slack_alignment_project_channels ALTER COLUMN install_id SET (pg_attver=55460480);
ALTER TABLE ONLY public.slack_alignment_project_channels ALTER COLUMN project_id SET (pg_attver=55460480);
ALTER TABLE ONLY public.slack_alignment_project_channels ALTER COLUMN channel_id SET (pg_attver=55460480);
ALTER TABLE ONLY public.slack_alignment_project_channels ALTER COLUMN created_at SET (pg_attver=55460480);
ALTER TABLE ONLY public.slack_alignment_project_channels ALTER COLUMN updated_at SET (pg_attver=55460480);

--
-- Name: slack_thread_list_events; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.slack_thread_list_events (
    install_id uuid NOT NULL,
    resource_id uuid NOT NULL,
    event_key text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    reply_ts text,
    reply_body_hash text,
    reply_claim_until timestamp with time zone,
    CONSTRAINT slack_thread_list_events_event_key_check CHECK (((char_length(event_key) >= 1) AND (char_length(event_key) <= 256)))
);
ALTER TABLE ONLY public.slack_thread_list_events ALTER COLUMN install_id SET (pg_attver=54328136);
ALTER TABLE ONLY public.slack_thread_list_events ALTER COLUMN resource_id SET (pg_attver=54328136);
ALTER TABLE ONLY public.slack_thread_list_events ALTER COLUMN event_key SET (pg_attver=54328136);
ALTER TABLE ONLY public.slack_thread_list_events ALTER COLUMN created_at SET (pg_attver=54328136);

--
-- Name: slack_thread_list_media; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.slack_thread_list_media (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    install_id uuid NOT NULL,
    resource_id uuid NOT NULL,
    media_id uuid NOT NULL,
    channel_id text NOT NULL,
    message_ts text,
    slack_file_id text,
    media_only boolean DEFAULT false NOT NULL,
    message_text text,
    actor_name text,
    images jsonb,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT slack_thread_list_media_actor_name_check CHECK (((actor_name IS NULL) OR ((char_length(actor_name) >= 1) AND (char_length(actor_name) <= 256)))),
    CONSTRAINT slack_thread_list_media_channel_id_check CHECK (((char_length(channel_id) >= 1) AND (char_length(channel_id) <= 256))),
    CONSTRAINT slack_thread_list_media_check CHECK (((message_ts IS NOT NULL) OR (slack_file_id IS NOT NULL))),
    CONSTRAINT slack_thread_list_media_images_check CHECK (((images IS NULL) OR (jsonb_typeof(images) = 'array'::text))),
    CONSTRAINT slack_thread_list_media_message_ts_check CHECK (((message_ts IS NULL) OR ((char_length(message_ts) >= 1) AND (char_length(message_ts) <= 64)))),
    CONSTRAINT slack_thread_list_media_slack_file_id_check CHECK (((slack_file_id IS NULL) OR ((char_length(slack_file_id) >= 1) AND (char_length(slack_file_id) <= 64))))
);
ALTER TABLE ONLY public.slack_thread_list_media ALTER COLUMN id SET (pg_attver=54607808);
ALTER TABLE ONLY public.slack_thread_list_media ALTER COLUMN install_id SET (pg_attver=54607808);
ALTER TABLE ONLY public.slack_thread_list_media ALTER COLUMN resource_id SET (pg_attver=54607808);
ALTER TABLE ONLY public.slack_thread_list_media ALTER COLUMN media_id SET (pg_attver=54607808);
ALTER TABLE ONLY public.slack_thread_list_media ALTER COLUMN channel_id SET (pg_attver=54607808);
ALTER TABLE ONLY public.slack_thread_list_media ALTER COLUMN message_ts SET (pg_attver=54607808);
ALTER TABLE ONLY public.slack_thread_list_media ALTER COLUMN slack_file_id SET (pg_attver=54607808);
ALTER TABLE ONLY public.slack_thread_list_media ALTER COLUMN media_only SET (pg_attver=54607808);
ALTER TABLE ONLY public.slack_thread_list_media ALTER COLUMN message_text SET (pg_attver=54607808);
ALTER TABLE ONLY public.slack_thread_list_media ALTER COLUMN actor_name SET (pg_attver=54607808);
ALTER TABLE ONLY public.slack_thread_list_media ALTER COLUMN images SET (pg_attver=54607808);
ALTER TABLE ONLY public.slack_thread_list_media ALTER COLUMN created_at SET (pg_attver=54607808);
ALTER TABLE ONLY public.slack_thread_list_media ALTER COLUMN updated_at SET (pg_attver=54607808);

--
-- Name: slack_thread_list_project_channels; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.slack_thread_list_project_channels (
    install_id uuid NOT NULL,
    project_id uuid NOT NULL,
    channel_id text,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT slack_thread_list_project_channels_channel_id_check CHECK (((channel_id IS NULL) OR ((char_length(channel_id) >= 1) AND (char_length(channel_id) <= 256))))
);
ALTER TABLE ONLY public.slack_thread_list_project_channels ALTER COLUMN install_id SET (pg_attver=54661472);
ALTER TABLE ONLY public.slack_thread_list_project_channels ALTER COLUMN project_id SET (pg_attver=54661472);
ALTER TABLE ONLY public.slack_thread_list_project_channels ALTER COLUMN channel_id SET (pg_attver=54661472);
ALTER TABLE ONLY public.slack_thread_list_project_channels ALTER COLUMN created_at SET (pg_attver=54661472);
ALTER TABLE ONLY public.slack_thread_list_project_channels ALTER COLUMN updated_at SET (pg_attver=54661472);

--
-- Name: slack_thread_list_rows; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.slack_thread_list_rows (
    install_id uuid NOT NULL,
    resource_id uuid NOT NULL,
    channel_id text NOT NULL,
    parent_ts text NOT NULL,
    parent_body_hash text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    retired_channel text,
    retired_parent_ts text,
    last_media_ts text,
    last_media_actor text,
    last_media_images jsonb,
    CONSTRAINT slack_thread_list_rows_channel_id_check CHECK (((char_length(channel_id) >= 1) AND (char_length(channel_id) <= 256))),
    CONSTRAINT slack_thread_list_rows_last_media_actor_check CHECK (((last_media_actor IS NULL) OR ((char_length(last_media_actor) >= 1) AND (char_length(last_media_actor) <= 256)))),
    CONSTRAINT slack_thread_list_rows_last_media_images_check CHECK (((last_media_images IS NULL) OR (jsonb_typeof(last_media_images) = 'array'::text))),
    CONSTRAINT slack_thread_list_rows_last_media_ts_check CHECK (((last_media_ts IS NULL) OR ((char_length(last_media_ts) >= 1) AND (char_length(last_media_ts) <= 64)))),
    CONSTRAINT slack_thread_list_rows_parent_body_hash_check CHECK (((char_length(parent_body_hash) >= 1) AND (char_length(parent_body_hash) <= 128))),
    CONSTRAINT slack_thread_list_rows_parent_ts_check CHECK (((char_length(parent_ts) >= 1) AND (char_length(parent_ts) <= 64))),
    CONSTRAINT slack_thread_list_rows_retired_channel_check CHECK (((retired_channel IS NULL) OR ((char_length(retired_channel) >= 1) AND (char_length(retired_channel) <= 256)))),
    CONSTRAINT slack_thread_list_rows_retired_parent_ts_check CHECK (((retired_parent_ts IS NULL) OR ((char_length(retired_parent_ts) >= 1) AND (char_length(retired_parent_ts) <= 64))))
);
ALTER TABLE ONLY public.slack_thread_list_rows ALTER COLUMN install_id SET (pg_attver=54301048);
ALTER TABLE ONLY public.slack_thread_list_rows ALTER COLUMN resource_id SET (pg_attver=54301048);
ALTER TABLE ONLY public.slack_thread_list_rows ALTER COLUMN channel_id SET (pg_attver=54301048);
ALTER TABLE ONLY public.slack_thread_list_rows ALTER COLUMN parent_ts SET (pg_attver=54301048);
ALTER TABLE ONLY public.slack_thread_list_rows ALTER COLUMN parent_body_hash SET (pg_attver=54301048);
ALTER TABLE ONLY public.slack_thread_list_rows ALTER COLUMN created_at SET (pg_attver=54301048);
ALTER TABLE ONLY public.slack_thread_list_rows ALTER COLUMN updated_at SET (pg_attver=54301048);
ALTER TABLE ONLY public.slack_thread_list_rows ALTER COLUMN retired_channel SET (pg_attver=54360776);
ALTER TABLE ONLY public.slack_thread_list_rows ALTER COLUMN retired_parent_ts SET (pg_attver=54361224);
ALTER TABLE ONLY public.slack_thread_list_rows ALTER COLUMN last_media_ts SET (pg_attver=54467424);
ALTER TABLE ONLY public.slack_thread_list_rows ALTER COLUMN last_media_actor SET (pg_attver=54467872);
ALTER TABLE ONLY public.slack_thread_list_rows ALTER COLUMN last_media_images SET (pg_attver=54468448);

--
-- Name: slack_thread_list_stop_notices; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.slack_thread_list_stop_notices (
    install_id uuid NOT NULL,
    channel_id text NOT NULL,
    reason text NOT NULL,
    external_user_id text NOT NULL,
    notified_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT slack_thread_list_stop_notices_channel_id_check CHECK (((char_length(channel_id) >= 1) AND (char_length(channel_id) <= 256))),
    CONSTRAINT slack_thread_list_stop_notices_external_user_id_check CHECK (((char_length(external_user_id) >= 1) AND (char_length(external_user_id) <= 256))),
    CONSTRAINT slack_thread_list_stop_notices_reason_check CHECK (((char_length(reason) >= 1) AND (char_length(reason) <= 64)))
);
ALTER TABLE ONLY public.slack_thread_list_stop_notices ALTER COLUMN install_id SET (pg_attver=54478312);
ALTER TABLE ONLY public.slack_thread_list_stop_notices ALTER COLUMN channel_id SET (pg_attver=54478312);
ALTER TABLE ONLY public.slack_thread_list_stop_notices ALTER COLUMN reason SET (pg_attver=54478312);
ALTER TABLE ONLY public.slack_thread_list_stop_notices ALTER COLUMN external_user_id SET (pg_attver=54478312);
ALTER TABLE ONLY public.slack_thread_list_stop_notices ALTER COLUMN notified_at SET (pg_attver=54478312);

--
-- Name: source_change_conflicts; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.source_change_conflicts (
    first_change uuid NOT NULL,
    second_change uuid NOT NULL,
    files text[] NOT NULL,
    CONSTRAINT source_change_conflicts_check CHECK (((first_change < second_change) AND (cardinality(files) > 0)))
);
ALTER TABLE ONLY public.source_change_conflicts ALTER COLUMN first_change SET (pg_attver=55425024);
ALTER TABLE ONLY public.source_change_conflicts ALTER COLUMN second_change SET (pg_attver=55425024);
ALTER TABLE ONLY public.source_change_conflicts ALTER COLUMN files SET (pg_attver=55425024);

--
-- Name: source_change_landings; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.source_change_landings (
    repository_id uuid NOT NULL,
    head_sha text NOT NULL,
    base_sha text NOT NULL,
    merge_base_sha text,
    landing text NOT NULL,
    conflicts jsonb DEFAULT '[]'::jsonb NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT source_change_landings_base_sha_check CHECK ((base_sha ~ '^[0-9a-f]{40,64}$'::text)),
    CONSTRAINT source_change_landings_conflicts_check CHECK ((jsonb_typeof(conflicts) = 'array'::text)),
    CONSTRAINT source_change_landings_head_sha_check CHECK ((head_sha ~ '^[0-9a-f]{40,64}$'::text)),
    CONSTRAINT source_change_landings_landing_check CHECK ((landing = ANY (ARRAY['clean'::text, 'merged'::text, 'conflict'::text]))),
    CONSTRAINT source_change_landings_merge_base_sha_check CHECK ((merge_base_sha ~ '^[0-9a-f]{40,64}$'::text))
);
ALTER TABLE ONLY public.source_change_landings ALTER COLUMN repository_id SET (pg_attver=53639736);
ALTER TABLE ONLY public.source_change_landings ALTER COLUMN head_sha SET (pg_attver=53639736);
ALTER TABLE ONLY public.source_change_landings ALTER COLUMN base_sha SET (pg_attver=53639736);
ALTER TABLE ONLY public.source_change_landings ALTER COLUMN merge_base_sha SET (pg_attver=53639736);
ALTER TABLE ONLY public.source_change_landings ALTER COLUMN landing SET (pg_attver=53639736);
ALTER TABLE ONLY public.source_change_landings ALTER COLUMN conflicts SET (pg_attver=53639736);
ALTER TABLE ONLY public.source_change_landings ALTER COLUMN updated_at SET (pg_attver=53639736);

--
-- Name: source_change_patches; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.source_change_patches (
    repository_id uuid NOT NULL,
    head_sha text NOT NULL,
    base_sha text NOT NULL,
    format smallint NOT NULL,
    files jsonb NOT NULL,
    diff text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT source_change_patches_base_sha_check CHECK ((base_sha ~ '^[0-9a-f]{40,64}$'::text)),
    CONSTRAINT source_change_patches_files_check CHECK ((jsonb_typeof(files) = 'array'::text)),
    CONSTRAINT source_change_patches_format_check CHECK ((format > 0)),
    CONSTRAINT source_change_patches_head_sha_check CHECK ((head_sha ~ '^[0-9a-f]{40,64}$'::text))
);
ALTER TABLE ONLY public.source_change_patches ALTER COLUMN repository_id SET (pg_attver=53605944);
ALTER TABLE ONLY public.source_change_patches ALTER COLUMN head_sha SET (pg_attver=53605944);
ALTER TABLE ONLY public.source_change_patches ALTER COLUMN base_sha SET (pg_attver=53605944);
ALTER TABLE ONLY public.source_change_patches ALTER COLUMN format SET (pg_attver=53605944);
ALTER TABLE ONLY public.source_change_patches ALTER COLUMN files SET (pg_attver=53605944);
ALTER TABLE ONLY public.source_change_patches ALTER COLUMN diff SET (pg_attver=53605944);
ALTER TABLE ONLY public.source_change_patches ALTER COLUMN created_at SET (pg_attver=53605944);

--
-- Name: source_commit_edges; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.source_commit_edges (
    repository_id uuid NOT NULL,
    sha text NOT NULL,
    parents text[] NOT NULL,
    CONSTRAINT source_commit_edges_parents_check CHECK ((cardinality(parents) <= 64)),
    CONSTRAINT source_commit_edges_sha_check CHECK ((sha ~ '^[0-9a-f]{40,64}$'::text))
);
ALTER TABLE ONLY public.source_commit_edges ALTER COLUMN repository_id SET (pg_attver=53674176);
ALTER TABLE ONLY public.source_commit_edges ALTER COLUMN sha SET (pg_attver=53674176);
ALTER TABLE ONLY public.source_commit_edges ALTER COLUMN parents SET (pg_attver=53674176);

--
-- Name: source_export_pulls; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.source_export_pulls (
    repository_id uuid NOT NULL,
    thread_id uuid NOT NULL,
    head_sha text,
    number text,
    url text,
    open boolean DEFAULT false NOT NULL,
    failures integer DEFAULT 0 NOT NULL,
    attempted_at timestamp with time zone,
    claimed_until timestamp with time zone,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    source_branch text DEFAULT ''::text NOT NULL,
    remote_branch text,
    last_error text
);
ALTER TABLE ONLY public.source_export_pulls ALTER COLUMN repository_id SET (pg_attver=52313304);
ALTER TABLE ONLY public.source_export_pulls ALTER COLUMN thread_id SET (pg_attver=52313304);
ALTER TABLE ONLY public.source_export_pulls ALTER COLUMN head_sha SET (pg_attver=52313304);
ALTER TABLE ONLY public.source_export_pulls ALTER COLUMN number SET (pg_attver=52313304);
ALTER TABLE ONLY public.source_export_pulls ALTER COLUMN url SET (pg_attver=52313304);
ALTER TABLE ONLY public.source_export_pulls ALTER COLUMN open SET (pg_attver=52313304);
ALTER TABLE ONLY public.source_export_pulls ALTER COLUMN failures SET (pg_attver=52313304);
ALTER TABLE ONLY public.source_export_pulls ALTER COLUMN attempted_at SET (pg_attver=52313304);
ALTER TABLE ONLY public.source_export_pulls ALTER COLUMN claimed_until SET (pg_attver=52313304);
ALTER TABLE ONLY public.source_export_pulls ALTER COLUMN updated_at SET (pg_attver=52313304);
ALTER TABLE ONLY public.source_export_pulls ALTER COLUMN source_branch SET (pg_attver=54728208);
ALTER TABLE ONLY public.source_export_pulls ALTER COLUMN remote_branch SET (pg_attver=54729472);
ALTER TABLE ONLY public.source_export_pulls ALTER COLUMN last_error SET (pg_attver=54730416);

--
-- Name: source_export_targets; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.source_export_targets (
    repository_id uuid NOT NULL,
    project_id uuid NOT NULL,
    kind text NOT NULL,
    remote text NOT NULL,
    secret_reference text NOT NULL,
    state text DEFAULT 'pending'::text NOT NULL,
    pushed_sha text,
    revision_sha text,
    attempted_at timestamp with time zone,
    failures integer DEFAULT 0 NOT NULL,
    claimed_until timestamp with time zone,
    created_by uuid NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    last_error text,
    sync_mode text DEFAULT 'mirror_only'::text NOT NULL,
    sync_mode_set_by uuid,
    reason text,
    reconcile jsonb,
    import_sha text,
    import_base_sha text,
    import_by uuid,
    imported_at timestamp with time zone,
    CONSTRAINT source_export_targets_kind_check CHECK ((kind = ANY (ARRAY['github'::text, 'gitlab'::text, 'bitbucket'::text, 'gitea'::text]))),
    CONSTRAINT source_export_targets_reason_check CHECK ((reason = ANY (ARRAY['remote_ahead'::text, 'conflict'::text, 'remote_rewritten'::text, 'unrelated'::text, 'linear_history'::text]))),
    CONSTRAINT source_export_targets_remote_check CHECK (((length(remote) >= 12) AND (length(remote) <= 2048))),
    CONSTRAINT source_export_targets_state_check CHECK ((state = ANY (ARRAY['pending'::text, 'current'::text, 'diverged'::text, 'failed'::text]))),
    CONSTRAINT source_export_targets_sync_mode_check CHECK ((sync_mode = ANY (ARRAY['mirror_only'::text, 'two_way'::text])))
);
ALTER TABLE ONLY public.source_export_targets ALTER COLUMN repository_id SET (pg_attver=52273832);
ALTER TABLE ONLY public.source_export_targets ALTER COLUMN project_id SET (pg_attver=52273832);
ALTER TABLE ONLY public.source_export_targets ALTER COLUMN kind SET (pg_attver=52273832);
ALTER TABLE ONLY public.source_export_targets ALTER COLUMN remote SET (pg_attver=52273832);
ALTER TABLE ONLY public.source_export_targets ALTER COLUMN secret_reference SET (pg_attver=52273832);
ALTER TABLE ONLY public.source_export_targets ALTER COLUMN state SET (pg_attver=52273832);
ALTER TABLE ONLY public.source_export_targets ALTER COLUMN pushed_sha SET (pg_attver=52273832);
ALTER TABLE ONLY public.source_export_targets ALTER COLUMN revision_sha SET (pg_attver=52273832);
ALTER TABLE ONLY public.source_export_targets ALTER COLUMN attempted_at SET (pg_attver=52273832);
ALTER TABLE ONLY public.source_export_targets ALTER COLUMN failures SET (pg_attver=52273832);
ALTER TABLE ONLY public.source_export_targets ALTER COLUMN claimed_until SET (pg_attver=52273832);
ALTER TABLE ONLY public.source_export_targets ALTER COLUMN created_by SET (pg_attver=52273832);
ALTER TABLE ONLY public.source_export_targets ALTER COLUMN created_at SET (pg_attver=52273832);
ALTER TABLE ONLY public.source_export_targets ALTER COLUMN updated_at SET (pg_attver=52273832);
ALTER TABLE ONLY public.source_export_targets ALTER COLUMN last_error SET (pg_attver=54727720);
ALTER TABLE ONLY public.source_export_targets ALTER COLUMN sync_mode SET (pg_attver=55209080);
ALTER TABLE ONLY public.source_export_targets ALTER COLUMN sync_mode_set_by SET (pg_attver=55210400);
ALTER TABLE ONLY public.source_export_targets ALTER COLUMN reason SET (pg_attver=55210848);
ALTER TABLE ONLY public.source_export_targets ALTER COLUMN reconcile SET (pg_attver=55211288);
ALTER TABLE ONLY public.source_export_targets ALTER COLUMN import_sha SET (pg_attver=55211728);
ALTER TABLE ONLY public.source_export_targets ALTER COLUMN import_base_sha SET (pg_attver=55212584);
ALTER TABLE ONLY public.source_export_targets ALTER COLUMN import_by SET (pg_attver=55213032);
ALTER TABLE ONLY public.source_export_targets ALTER COLUMN imported_at SET (pg_attver=55213472);

--
-- Name: source_merged_revisions; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.source_merged_revisions (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    project_id uuid NOT NULL,
    provider text NOT NULL,
    repository_id text NOT NULL,
    branch_ref text NOT NULL,
    commit_sha text NOT NULL,
    tree_sha text NOT NULL,
    approval_reference text NOT NULL,
    merged_at timestamp with time zone NOT NULL,
    observed_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT source_merged_revisions_approval_reference_check CHECK (((length(approval_reference) >= 1) AND (length(approval_reference) <= 1024))),
    CONSTRAINT source_merged_revisions_branch_ref_check CHECK (((branch_ref ~~ 'refs/heads/%'::text) AND ((length(branch_ref) >= 12) AND (length(branch_ref) <= 266)))),
    CONSTRAINT source_merged_revisions_commit_sha_check CHECK ((commit_sha ~ '^([0-9a-f]{40}|[0-9a-f]{64})$'::text)),
    CONSTRAINT source_merged_revisions_provider_check CHECK ((provider = ANY (ARRAY['github'::text, 'our_git'::text]))),
    CONSTRAINT source_merged_revisions_repository_id_check CHECK (((length(repository_id) >= 1) AND (length(repository_id) <= 256))),
    CONSTRAINT source_merged_revisions_tree_sha_check CHECK ((tree_sha ~ '^([0-9a-f]{40}|[0-9a-f]{64})$'::text))
);
ALTER TABLE ONLY public.source_merged_revisions ALTER COLUMN id SET (pg_attver=50863576);
ALTER TABLE ONLY public.source_merged_revisions ALTER COLUMN project_id SET (pg_attver=50863576);
ALTER TABLE ONLY public.source_merged_revisions ALTER COLUMN provider SET (pg_attver=50863576);
ALTER TABLE ONLY public.source_merged_revisions ALTER COLUMN repository_id SET (pg_attver=50863576);
ALTER TABLE ONLY public.source_merged_revisions ALTER COLUMN branch_ref SET (pg_attver=50863576);
ALTER TABLE ONLY public.source_merged_revisions ALTER COLUMN commit_sha SET (pg_attver=50863576);
ALTER TABLE ONLY public.source_merged_revisions ALTER COLUMN tree_sha SET (pg_attver=50863576);
ALTER TABLE ONLY public.source_merged_revisions ALTER COLUMN approval_reference SET (pg_attver=50863576);
ALTER TABLE ONLY public.source_merged_revisions ALTER COLUMN merged_at SET (pg_attver=50863576);
ALTER TABLE ONLY public.source_merged_revisions ALTER COLUMN observed_at SET (pg_attver=50863576);

--
-- Name: source_release_scopes; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.source_release_scopes (
    project_id uuid NOT NULL,
    provider text NOT NULL,
    repository_id text NOT NULL,
    backend_tenant_id text NOT NULL,
    backend_project_id text NOT NULL,
    credentials_project_id uuid NOT NULL,
    CONSTRAINT source_release_scopes_provider_check CHECK ((provider = ANY (ARRAY['our_git'::text, 'github'::text])))
);
ALTER TABLE ONLY public.source_release_scopes ALTER COLUMN project_id SET (pg_attver=51810816);
ALTER TABLE ONLY public.source_release_scopes ALTER COLUMN provider SET (pg_attver=51810816);
ALTER TABLE ONLY public.source_release_scopes ALTER COLUMN repository_id SET (pg_attver=51810816);
ALTER TABLE ONLY public.source_release_scopes ALTER COLUMN backend_tenant_id SET (pg_attver=51810816);
ALTER TABLE ONLY public.source_release_scopes ALTER COLUMN backend_project_id SET (pg_attver=51810816);
ALTER TABLE ONLY public.source_release_scopes ALTER COLUMN credentials_project_id SET (pg_attver=51810816);

--
-- Name: source_repository_refs; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.source_repository_refs (
    full_name text NOT NULL,
    version bigint NOT NULL,
    CONSTRAINT source_repository_refs_full_name_check CHECK (((char_length(full_name) >= 1) AND (char_length(full_name) <= 512)))
);
ALTER TABLE ONLY public.source_repository_refs ALTER COLUMN full_name SET (pg_attver=53698296);
ALTER TABLE ONLY public.source_repository_refs ALTER COLUMN version SET (pg_attver=53698296);

--
-- Name: source_repository_refs_version; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.source_repository_refs_version
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

--
-- Name: source_review_operations; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.source_review_operations (
    id uuid NOT NULL,
    project_id uuid NOT NULL,
    actor_id uuid NOT NULL,
    change_id text NOT NULL,
    head_sha text NOT NULL,
    base_sha text NOT NULL,
    merge_method text NOT NULL,
    stage text DEFAULT 'pending'::text NOT NULL,
    merge_sha text,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    head_ref text,
    claim uuid,
    claimed_at timestamp with time zone,
    CONSTRAINT source_review_operations_merge_method_check CHECK ((merge_method = ANY (ARRAY['squash'::text, 'merge'::text, 'rebase'::text]))),
    CONSTRAINT source_review_operations_stage_check CHECK ((stage = ANY (ARRAY['pending'::text, 'reviewed'::text, 'merged'::text])))
);
ALTER TABLE ONLY public.source_review_operations ALTER COLUMN id SET (pg_attver=51571768);
ALTER TABLE ONLY public.source_review_operations ALTER COLUMN project_id SET (pg_attver=51571768);
ALTER TABLE ONLY public.source_review_operations ALTER COLUMN actor_id SET (pg_attver=51571768);
ALTER TABLE ONLY public.source_review_operations ALTER COLUMN change_id SET (pg_attver=51571768);
ALTER TABLE ONLY public.source_review_operations ALTER COLUMN head_sha SET (pg_attver=51571768);
ALTER TABLE ONLY public.source_review_operations ALTER COLUMN base_sha SET (pg_attver=51571768);
ALTER TABLE ONLY public.source_review_operations ALTER COLUMN merge_method SET (pg_attver=51571768);
ALTER TABLE ONLY public.source_review_operations ALTER COLUMN stage SET (pg_attver=51571768);
ALTER TABLE ONLY public.source_review_operations ALTER COLUMN merge_sha SET (pg_attver=51571768);
ALTER TABLE ONLY public.source_review_operations ALTER COLUMN created_at SET (pg_attver=51571768);
ALTER TABLE ONLY public.source_review_operations ALTER COLUMN updated_at SET (pg_attver=51571768);
ALTER TABLE ONLY public.source_review_operations ALTER COLUMN head_ref SET (pg_attver=52093456);
ALTER TABLE ONLY public.source_review_operations ALTER COLUMN claim SET (pg_attver=53815776);
ALTER TABLE ONLY public.source_review_operations ALTER COLUMN claimed_at SET (pg_attver=53816216);

--
-- Name: source_submissions; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.source_submissions (
    id uuid NOT NULL,
    project_id uuid NOT NULL,
    thread_id uuid NOT NULL,
    repository_id uuid NOT NULL,
    base_sha text NOT NULL,
    head_sha text NOT NULL,
    tree_sha text NOT NULL,
    state text DEFAULT 'pending'::text NOT NULL,
    requested_by uuid NOT NULL,
    approved_by uuid,
    approved_at timestamp with time zone,
    merge_sha text,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    rejected_by uuid,
    rejected_at timestamp with time zone,
    file_stats jsonb,
    source_branch text,
    description text,
    head_pushed_at timestamp with time zone
);
ALTER TABLE ONLY public.source_submissions ALTER COLUMN id SET (pg_attver=50914952);
ALTER TABLE ONLY public.source_submissions ALTER COLUMN project_id SET (pg_attver=50914952);
ALTER TABLE ONLY public.source_submissions ALTER COLUMN thread_id SET (pg_attver=50914952);
ALTER TABLE ONLY public.source_submissions ALTER COLUMN repository_id SET (pg_attver=50914952);
ALTER TABLE ONLY public.source_submissions ALTER COLUMN base_sha SET (pg_attver=50914952);
ALTER TABLE ONLY public.source_submissions ALTER COLUMN head_sha SET (pg_attver=50914952);
ALTER TABLE ONLY public.source_submissions ALTER COLUMN tree_sha SET (pg_attver=50914952);
ALTER TABLE ONLY public.source_submissions ALTER COLUMN state SET (pg_attver=50914952);
ALTER TABLE ONLY public.source_submissions ALTER COLUMN requested_by SET (pg_attver=50914952);
ALTER TABLE ONLY public.source_submissions ALTER COLUMN approved_by SET (pg_attver=50914952);
ALTER TABLE ONLY public.source_submissions ALTER COLUMN approved_at SET (pg_attver=50914952);
ALTER TABLE ONLY public.source_submissions ALTER COLUMN merge_sha SET (pg_attver=50914952);
ALTER TABLE ONLY public.source_submissions ALTER COLUMN created_at SET (pg_attver=50914952);
ALTER TABLE ONLY public.source_submissions ALTER COLUMN updated_at SET (pg_attver=50914952);
ALTER TABLE ONLY public.source_submissions ALTER COLUMN rejected_by SET (pg_attver=51873528);
ALTER TABLE ONLY public.source_submissions ALTER COLUMN rejected_at SET (pg_attver=51873968);
ALTER TABLE ONLY public.source_submissions ALTER COLUMN file_stats SET (pg_attver=52500264);
ALTER TABLE ONLY public.source_submissions ALTER COLUMN source_branch SET (pg_attver=52751120);
ALTER TABLE ONLY public.source_submissions ALTER COLUMN description SET (pg_attver=53747656);
ALTER TABLE ONLY public.source_submissions ALTER COLUMN head_pushed_at SET (pg_attver=55203840);

--
-- Name: studio_failure_records; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.studio_failure_records (
    error_id text NOT NULL,
    org_id uuid,
    project_id uuid,
    conversation_id uuid,
    thread_id uuid,
    error_code text NOT NULL,
    component text NOT NULL,
    sanitized_reason text NOT NULL,
    release_sha text,
    version text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT studio_failure_records_component_check CHECK (((char_length(component) >= 1) AND (char_length(component) <= 64))),
    CONSTRAINT studio_failure_records_error_code_check CHECK (((char_length(error_code) >= 1) AND (char_length(error_code) <= 128))),
    CONSTRAINT studio_failure_records_error_id_check CHECK (((char_length(error_id) >= 1) AND (char_length(error_id) <= 128))),
    CONSTRAINT studio_failure_records_release_sha_check CHECK (((release_sha IS NULL) OR ((char_length(release_sha) >= 1) AND (char_length(release_sha) <= 128)))),
    CONSTRAINT studio_failure_records_sanitized_reason_check CHECK (((char_length(sanitized_reason) >= 1) AND (char_length(sanitized_reason) <= 512))),
    CONSTRAINT studio_failure_records_version_check CHECK (((char_length(version) >= 1) AND (char_length(version) <= 64)))
);
ALTER TABLE ONLY public.studio_failure_records ALTER COLUMN error_id SET (pg_attver=54956536);
ALTER TABLE ONLY public.studio_failure_records ALTER COLUMN org_id SET (pg_attver=54956536);
ALTER TABLE ONLY public.studio_failure_records ALTER COLUMN project_id SET (pg_attver=54956536);
ALTER TABLE ONLY public.studio_failure_records ALTER COLUMN conversation_id SET (pg_attver=54956536);
ALTER TABLE ONLY public.studio_failure_records ALTER COLUMN thread_id SET (pg_attver=54956536);
ALTER TABLE ONLY public.studio_failure_records ALTER COLUMN error_code SET (pg_attver=54956536);
ALTER TABLE ONLY public.studio_failure_records ALTER COLUMN component SET (pg_attver=54956536);
ALTER TABLE ONLY public.studio_failure_records ALTER COLUMN sanitized_reason SET (pg_attver=54956536);
ALTER TABLE ONLY public.studio_failure_records ALTER COLUMN release_sha SET (pg_attver=54956536);
ALTER TABLE ONLY public.studio_failure_records ALTER COLUMN version SET (pg_attver=54956536);
ALTER TABLE ONLY public.studio_failure_records ALTER COLUMN created_at SET (pg_attver=54956536);

--
-- Name: team_code_checkpoint_parts; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.team_code_checkpoint_parts (
    thread_id uuid NOT NULL,
    digest text NOT NULL,
    part bigint NOT NULL,
    sha256 text NOT NULL,
    size bigint NOT NULL,
    object jsonb NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT team_code_checkpoint_parts_digest_check CHECK ((digest ~ '^[0-9a-f]{64}$'::text)),
    CONSTRAINT team_code_checkpoint_parts_part_check CHECK (((part >= 0) AND (part < 16))),
    CONSTRAINT team_code_checkpoint_parts_sha256_check CHECK ((sha256 ~ '^[0-9a-f]{64}$'::text)),
    CONSTRAINT team_code_checkpoint_parts_size_check CHECK (((size > 0) AND (size <= 1048576)))
);
ALTER TABLE ONLY public.team_code_checkpoint_parts ALTER COLUMN thread_id SET (pg_attver=50067928);
ALTER TABLE ONLY public.team_code_checkpoint_parts ALTER COLUMN digest SET (pg_attver=50067928);
ALTER TABLE ONLY public.team_code_checkpoint_parts ALTER COLUMN part SET (pg_attver=50067928);
ALTER TABLE ONLY public.team_code_checkpoint_parts ALTER COLUMN sha256 SET (pg_attver=50067928);
ALTER TABLE ONLY public.team_code_checkpoint_parts ALTER COLUMN size SET (pg_attver=50067928);
ALTER TABLE ONLY public.team_code_checkpoint_parts ALTER COLUMN object SET (pg_attver=50067928);
ALTER TABLE ONLY public.team_code_checkpoint_parts ALTER COLUMN created_at SET (pg_attver=50067928);

--
-- Name: team_code_checkpoints; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.team_code_checkpoints (
    id uuid NOT NULL,
    thread_id uuid NOT NULL,
    digest text NOT NULL,
    size bigint NOT NULL,
    parts bigint NOT NULL,
    generation bigint NOT NULL,
    sandbox_id text NOT NULL,
    repositories jsonb NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    progressed_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT team_code_checkpoints_digest_check CHECK ((digest ~ '^[0-9a-f]{64}$'::text)),
    CONSTRAINT team_code_checkpoints_generation_check CHECK ((generation > 0)),
    CONSTRAINT team_code_checkpoints_parts_check CHECK (((parts >= 1) AND (parts <= 16))),
    CONSTRAINT team_code_checkpoints_size_check CHECK (((size > 0) AND (size <= 16777216)))
);
ALTER TABLE ONLY public.team_code_checkpoints ALTER COLUMN id SET (pg_attver=50094888);
ALTER TABLE ONLY public.team_code_checkpoints ALTER COLUMN thread_id SET (pg_attver=50094888);
ALTER TABLE ONLY public.team_code_checkpoints ALTER COLUMN digest SET (pg_attver=50094888);
ALTER TABLE ONLY public.team_code_checkpoints ALTER COLUMN size SET (pg_attver=50094888);
ALTER TABLE ONLY public.team_code_checkpoints ALTER COLUMN parts SET (pg_attver=50094888);
ALTER TABLE ONLY public.team_code_checkpoints ALTER COLUMN generation SET (pg_attver=50094888);
ALTER TABLE ONLY public.team_code_checkpoints ALTER COLUMN sandbox_id SET (pg_attver=50094888);
ALTER TABLE ONLY public.team_code_checkpoints ALTER COLUMN repositories SET (pg_attver=50094888);
ALTER TABLE ONLY public.team_code_checkpoints ALTER COLUMN created_at SET (pg_attver=50094888);
ALTER TABLE ONLY public.team_code_checkpoints ALTER COLUMN progressed_at SET (pg_attver=52125648);

--
-- Name: team_coding_attempts; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.team_coding_attempts (
    thread_id uuid NOT NULL,
    attempt_id text NOT NULL,
    harness text NOT NULL,
    native_session_id text,
    turn integer NOT NULL,
    state text NOT NULL,
    generation bigint NOT NULL,
    exit_code integer,
    cancelled boolean DEFAULT false NOT NULL,
    member_id uuid NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    output_bytes bigint,
    progressed_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT team_coding_attempts_turn_check CHECK ((turn > 0))
);
ALTER TABLE ONLY public.team_coding_attempts ALTER COLUMN thread_id SET (pg_attver=47803056);
ALTER TABLE ONLY public.team_coding_attempts ALTER COLUMN attempt_id SET (pg_attver=47803056);
ALTER TABLE ONLY public.team_coding_attempts ALTER COLUMN harness SET (pg_attver=47803056);
ALTER TABLE ONLY public.team_coding_attempts ALTER COLUMN native_session_id SET (pg_attver=47803056);
ALTER TABLE ONLY public.team_coding_attempts ALTER COLUMN turn SET (pg_attver=47803056);
ALTER TABLE ONLY public.team_coding_attempts ALTER COLUMN state SET (pg_attver=47803056);
ALTER TABLE ONLY public.team_coding_attempts ALTER COLUMN generation SET (pg_attver=47803056);
ALTER TABLE ONLY public.team_coding_attempts ALTER COLUMN exit_code SET (pg_attver=47803056);
ALTER TABLE ONLY public.team_coding_attempts ALTER COLUMN cancelled SET (pg_attver=47803056);
ALTER TABLE ONLY public.team_coding_attempts ALTER COLUMN member_id SET (pg_attver=47803056);
ALTER TABLE ONLY public.team_coding_attempts ALTER COLUMN created_at SET (pg_attver=47803056);
ALTER TABLE ONLY public.team_coding_attempts ALTER COLUMN updated_at SET (pg_attver=47803056);
ALTER TABLE ONLY public.team_coding_attempts ALTER COLUMN output_bytes SET (pg_attver=52123688);
ALTER TABLE ONLY public.team_coding_attempts ALTER COLUMN progressed_at SET (pg_attver=52124200);

--
-- Name: team_coding_operations; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.team_coding_operations (
    thread_id uuid NOT NULL,
    operation_id text NOT NULL,
    attempt_id text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY public.team_coding_operations ALTER COLUMN thread_id SET (pg_attver=47824624);
ALTER TABLE ONLY public.team_coding_operations ALTER COLUMN operation_id SET (pg_attver=47824624);
ALTER TABLE ONLY public.team_coding_operations ALTER COLUMN attempt_id SET (pg_attver=47824624);
ALTER TABLE ONLY public.team_coding_operations ALTER COLUMN created_at SET (pg_attver=47824624);

--
-- Name: team_coding_turns; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.team_coding_turns (
    thread_id uuid NOT NULL,
    attempt_id text NOT NULL,
    turn bigint NOT NULL,
    generation bigint NOT NULL,
    harness text NOT NULL,
    started_at timestamp with time zone DEFAULT now() NOT NULL,
    last_seen_at timestamp with time zone DEFAULT now() NOT NULL,
    ended_at timestamp with time zone,
    final_state text,
    CONSTRAINT team_coding_turns_check CHECK (((ended_at IS NULL) = (final_state IS NULL))),
    CONSTRAINT team_coding_turns_check1 CHECK ((last_seen_at >= started_at)),
    CONSTRAINT team_coding_turns_check2 CHECK (((ended_at IS NULL) OR (ended_at >= started_at))),
    CONSTRAINT team_coding_turns_final_state_check CHECK ((final_state = ANY (ARRAY['idle'::text, 'failed'::text, 'cancelled'::text, 'interrupted'::text, 'exited_unobserved'::text]))),
    CONSTRAINT team_coding_turns_generation_check CHECK ((generation > 0)),
    CONSTRAINT team_coding_turns_harness_check CHECK ((harness = ANY (ARRAY['claude'::text, 'codex'::text, 'cursor'::text, 'native'::text]))),
    CONSTRAINT team_coding_turns_turn_check CHECK ((turn > 0))
);
ALTER TABLE ONLY public.team_coding_turns ALTER COLUMN thread_id SET (pg_attver=54412800);
ALTER TABLE ONLY public.team_coding_turns ALTER COLUMN attempt_id SET (pg_attver=54412800);
ALTER TABLE ONLY public.team_coding_turns ALTER COLUMN turn SET (pg_attver=54412800);
ALTER TABLE ONLY public.team_coding_turns ALTER COLUMN generation SET (pg_attver=54412800);
ALTER TABLE ONLY public.team_coding_turns ALTER COLUMN harness SET (pg_attver=54412800);
ALTER TABLE ONLY public.team_coding_turns ALTER COLUMN started_at SET (pg_attver=54412800);
ALTER TABLE ONLY public.team_coding_turns ALTER COLUMN last_seen_at SET (pg_attver=54412800);
ALTER TABLE ONLY public.team_coding_turns ALTER COLUMN ended_at SET (pg_attver=54412800);
ALTER TABLE ONLY public.team_coding_turns ALTER COLUMN final_state SET (pg_attver=54412800);

--
-- Name: team_delegations; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.team_delegations (
    conversation_id uuid NOT NULL,
    operation_id text NOT NULL,
    request_sha256 text NOT NULL,
    thread_id uuid NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY public.team_delegations ALTER COLUMN conversation_id SET (pg_attver=47842936);
ALTER TABLE ONLY public.team_delegations ALTER COLUMN operation_id SET (pg_attver=47842936);
ALTER TABLE ONLY public.team_delegations ALTER COLUMN request_sha256 SET (pg_attver=47842936);
ALTER TABLE ONLY public.team_delegations ALTER COLUMN thread_id SET (pg_attver=47842936);
ALTER TABLE ONLY public.team_delegations ALTER COLUMN created_at SET (pg_attver=47842936);

--
-- Name: team_deliveries; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.team_deliveries (
    id uuid NOT NULL,
    thread_id uuid NOT NULL,
    question_id uuid,
    text text NOT NULL,
    state text DEFAULT 'queued'::text NOT NULL,
    attempts integer DEFAULT 0 NOT NULL,
    next_attempt_at timestamp with time zone DEFAULT now() NOT NULL,
    origin_actor_id uuid,
    origin_grant_id uuid,
    operation_id text,
    sequence bigint NOT NULL,
    retry_after_attempt integer DEFAULT 0 NOT NULL,
    failure_code text,
    recovery_generation bigint
);
ALTER TABLE ONLY public.team_deliveries ALTER COLUMN id SET (pg_attver=47687400);
ALTER TABLE ONLY public.team_deliveries ALTER COLUMN thread_id SET (pg_attver=47687400);
ALTER TABLE ONLY public.team_deliveries ALTER COLUMN question_id SET (pg_attver=47687400);
ALTER TABLE ONLY public.team_deliveries ALTER COLUMN text SET (pg_attver=47687400);
ALTER TABLE ONLY public.team_deliveries ALTER COLUMN state SET (pg_attver=47687400);
ALTER TABLE ONLY public.team_deliveries ALTER COLUMN attempts SET (pg_attver=47687400);
ALTER TABLE ONLY public.team_deliveries ALTER COLUMN next_attempt_at SET (pg_attver=47687400);
ALTER TABLE ONLY public.team_deliveries ALTER COLUMN origin_actor_id SET (pg_attver=47687400);
ALTER TABLE ONLY public.team_deliveries ALTER COLUMN origin_grant_id SET (pg_attver=47687400);
ALTER TABLE ONLY public.team_deliveries ALTER COLUMN operation_id SET (pg_attver=47687400);
ALTER TABLE ONLY public.team_deliveries ALTER COLUMN sequence SET (pg_attver=47687400);
ALTER TABLE ONLY public.team_deliveries ALTER COLUMN retry_after_attempt SET (pg_attver=47687400);
ALTER TABLE ONLY public.team_deliveries ALTER COLUMN failure_code SET (pg_attver=47687400);
ALTER TABLE ONLY public.team_deliveries ALTER COLUMN recovery_generation SET (pg_attver=51663768);

--
-- Name: team_deliveries_sequence_seq; Type: SEQUENCE; Schema: public; Owner: -
--

CREATE SEQUENCE public.team_deliveries_sequence_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

--
-- Name: team_deliveries_sequence_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: -
--

ALTER SEQUENCE public.team_deliveries_sequence_seq OWNED BY public.team_deliveries.sequence;

--
-- Name: team_delivery_bindings; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.team_delivery_bindings (
    id uuid NOT NULL,
    thread_id uuid NOT NULL,
    generation bigint NOT NULL,
    sandbox_id text NOT NULL,
    sandbox_name text NOT NULL,
    route_url text NOT NULL,
    state text DEFAULT 'active'::text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    revoked_at timestamp with time zone,
    revoke_reason text,
    variables_snapshot jsonb,
    preview_ports bigint[] DEFAULT '{}'::bigint[] NOT NULL,
    sandbox_size text,
    sandbox_docker boolean,
    CONSTRAINT team_delivery_bindings_generation_check CHECK ((generation > 0)),
    CONSTRAINT team_delivery_bindings_state_check CHECK ((state = ANY (ARRAY['active'::text, 'revoked'::text])))
);
ALTER TABLE ONLY public.team_delivery_bindings ALTER COLUMN id SET (pg_attver=47761440);
ALTER TABLE ONLY public.team_delivery_bindings ALTER COLUMN thread_id SET (pg_attver=47761440);
ALTER TABLE ONLY public.team_delivery_bindings ALTER COLUMN generation SET (pg_attver=47761440);
ALTER TABLE ONLY public.team_delivery_bindings ALTER COLUMN sandbox_id SET (pg_attver=47761440);
ALTER TABLE ONLY public.team_delivery_bindings ALTER COLUMN sandbox_name SET (pg_attver=47761440);
ALTER TABLE ONLY public.team_delivery_bindings ALTER COLUMN route_url SET (pg_attver=47761440);
ALTER TABLE ONLY public.team_delivery_bindings ALTER COLUMN state SET (pg_attver=47761440);
ALTER TABLE ONLY public.team_delivery_bindings ALTER COLUMN created_at SET (pg_attver=47761440);
ALTER TABLE ONLY public.team_delivery_bindings ALTER COLUMN revoked_at SET (pg_attver=47761440);
ALTER TABLE ONLY public.team_delivery_bindings ALTER COLUMN revoke_reason SET (pg_attver=47761440);
ALTER TABLE ONLY public.team_delivery_bindings ALTER COLUMN variables_snapshot SET (pg_attver=50784832);
ALTER TABLE ONLY public.team_delivery_bindings ALTER COLUMN preview_ports SET (pg_attver=51604208);
ALTER TABLE ONLY public.team_delivery_bindings ALTER COLUMN sandbox_size SET (pg_attver=54242040);
ALTER TABLE ONLY public.team_delivery_bindings ALTER COLUMN sandbox_docker SET (pg_attver=54242552);

--
-- Name: team_delivery_environments; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.team_delivery_environments (
    thread_id uuid NOT NULL,
    provider text NOT NULL,
    phase text DEFAULT 'requested'::text NOT NULL,
    generation bigint DEFAULT 0 NOT NULL,
    sandbox_id text,
    sandbox_name text,
    route_url text,
    wake_requested_at timestamp with time zone,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    lost_reason text,
    provider_revision bigint DEFAULT 1 NOT NULL,
    applied_provider_revision bigint DEFAULT 0 NOT NULL,
    last_preview_at timestamp with time zone,
    preview_hold_started_at timestamp with time zone,
    retire_reason text,
    hosted_coding boolean DEFAULT false NOT NULL,
    stop_requested_at timestamp with time zone,
    CONSTRAINT team_delivery_environments_generation_check CHECK ((generation >= 0)),
    CONSTRAINT team_delivery_environments_provider_check CHECK ((provider = 'openshell'::text))
);
ALTER TABLE ONLY public.team_delivery_environments ALTER COLUMN thread_id SET (pg_attver=47737288);
ALTER TABLE ONLY public.team_delivery_environments ALTER COLUMN provider SET (pg_attver=47737288);
ALTER TABLE ONLY public.team_delivery_environments ALTER COLUMN phase SET (pg_attver=47737288);
ALTER TABLE ONLY public.team_delivery_environments ALTER COLUMN generation SET (pg_attver=47737288);
ALTER TABLE ONLY public.team_delivery_environments ALTER COLUMN sandbox_id SET (pg_attver=47737288);
ALTER TABLE ONLY public.team_delivery_environments ALTER COLUMN sandbox_name SET (pg_attver=47737288);
ALTER TABLE ONLY public.team_delivery_environments ALTER COLUMN route_url SET (pg_attver=47737288);
ALTER TABLE ONLY public.team_delivery_environments ALTER COLUMN wake_requested_at SET (pg_attver=47737288);
ALTER TABLE ONLY public.team_delivery_environments ALTER COLUMN updated_at SET (pg_attver=47737288);
ALTER TABLE ONLY public.team_delivery_environments ALTER COLUMN lost_reason SET (pg_attver=47737288);
ALTER TABLE ONLY public.team_delivery_environments ALTER COLUMN provider_revision SET (pg_attver=50226896);
ALTER TABLE ONLY public.team_delivery_environments ALTER COLUMN applied_provider_revision SET (pg_attver=50228456);
ALTER TABLE ONLY public.team_delivery_environments ALTER COLUMN last_preview_at SET (pg_attver=51605720);
ALTER TABLE ONLY public.team_delivery_environments ALTER COLUMN preview_hold_started_at SET (pg_attver=51606168);
ALTER TABLE ONLY public.team_delivery_environments ALTER COLUMN retire_reason SET (pg_attver=51799680);
ALTER TABLE ONLY public.team_delivery_environments ALTER COLUMN hosted_coding SET (pg_attver=52268888);
ALTER TABLE ONLY public.team_delivery_environments ALTER COLUMN stop_requested_at SET (pg_attver=54402296);

--
-- Name: team_delivery_recoveries; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.team_delivery_recoveries (
    thread_id uuid NOT NULL,
    generation bigint NOT NULL,
    lost_generation bigint NOT NULL,
    lost_sandbox_id text,
    sandbox_id text NOT NULL,
    restarted boolean NOT NULL,
    lost_reason text,
    lost_at timestamp with time zone NOT NULL,
    recovered_at timestamp with time zone DEFAULT now() NOT NULL,
    checkpoint_id uuid,
    checkpoint_saved_at timestamp with time zone,
    capture_window_seconds bigint,
    capture_bound_seconds bigint NOT NULL,
    within_bound boolean NOT NULL,
    reconciled_at timestamp with time zone,
    CONSTRAINT team_delivery_recoveries_capture_bound_seconds_check CHECK ((capture_bound_seconds > 0)),
    CONSTRAINT team_delivery_recoveries_capture_window_seconds_check CHECK ((capture_window_seconds >= 0)),
    CONSTRAINT team_delivery_recoveries_check CHECK ((within_bound = ((capture_window_seconds IS NOT NULL) AND (capture_window_seconds <= capture_bound_seconds)))),
    CONSTRAINT team_delivery_recoveries_generation_check CHECK ((generation > 0)),
    CONSTRAINT team_delivery_recoveries_lost_generation_check CHECK ((lost_generation >= 0))
);
ALTER TABLE ONLY public.team_delivery_recoveries ALTER COLUMN thread_id SET (pg_attver=50368792);
ALTER TABLE ONLY public.team_delivery_recoveries ALTER COLUMN generation SET (pg_attver=50368792);
ALTER TABLE ONLY public.team_delivery_recoveries ALTER COLUMN lost_generation SET (pg_attver=50368792);
ALTER TABLE ONLY public.team_delivery_recoveries ALTER COLUMN lost_sandbox_id SET (pg_attver=50368792);
ALTER TABLE ONLY public.team_delivery_recoveries ALTER COLUMN sandbox_id SET (pg_attver=50368792);
ALTER TABLE ONLY public.team_delivery_recoveries ALTER COLUMN restarted SET (pg_attver=50368792);
ALTER TABLE ONLY public.team_delivery_recoveries ALTER COLUMN lost_reason SET (pg_attver=50368792);
ALTER TABLE ONLY public.team_delivery_recoveries ALTER COLUMN lost_at SET (pg_attver=50368792);
ALTER TABLE ONLY public.team_delivery_recoveries ALTER COLUMN recovered_at SET (pg_attver=50368792);
ALTER TABLE ONLY public.team_delivery_recoveries ALTER COLUMN checkpoint_id SET (pg_attver=50368792);
ALTER TABLE ONLY public.team_delivery_recoveries ALTER COLUMN checkpoint_saved_at SET (pg_attver=50368792);
ALTER TABLE ONLY public.team_delivery_recoveries ALTER COLUMN capture_window_seconds SET (pg_attver=50368792);
ALTER TABLE ONLY public.team_delivery_recoveries ALTER COLUMN capture_bound_seconds SET (pg_attver=50368792);
ALTER TABLE ONLY public.team_delivery_recoveries ALTER COLUMN within_bound SET (pg_attver=50368792);
ALTER TABLE ONLY public.team_delivery_recoveries ALTER COLUMN reconciled_at SET (pg_attver=50368792);

--
-- Name: team_delivery_retries; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.team_delivery_retries (
    thread_id uuid NOT NULL,
    actor_id uuid NOT NULL,
    operation_id text NOT NULL,
    delivery_id uuid NOT NULL,
    grant_id uuid NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY public.team_delivery_retries ALTER COLUMN thread_id SET (pg_attver=47721888);
ALTER TABLE ONLY public.team_delivery_retries ALTER COLUMN actor_id SET (pg_attver=47721888);
ALTER TABLE ONLY public.team_delivery_retries ALTER COLUMN operation_id SET (pg_attver=47721888);
ALTER TABLE ONLY public.team_delivery_retries ALTER COLUMN delivery_id SET (pg_attver=47721888);
ALTER TABLE ONLY public.team_delivery_retries ALTER COLUMN grant_id SET (pg_attver=47721888);
ALTER TABLE ONLY public.team_delivery_retries ALTER COLUMN created_at SET (pg_attver=47721888);

--
-- Name: team_delivery_suspensions; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.team_delivery_suspensions (
    thread_id uuid NOT NULL,
    generation bigint NOT NULL,
    binding_id uuid NOT NULL,
    operation_id text NOT NULL,
    draft_checkpoint text NOT NULL,
    requested_at timestamp with time zone DEFAULT now() NOT NULL,
    acknowledged_at timestamp with time zone,
    stopped_at timestamp with time zone
);
ALTER TABLE ONLY public.team_delivery_suspensions ALTER COLUMN thread_id SET (pg_attver=47786776);
ALTER TABLE ONLY public.team_delivery_suspensions ALTER COLUMN generation SET (pg_attver=47786776);
ALTER TABLE ONLY public.team_delivery_suspensions ALTER COLUMN binding_id SET (pg_attver=47786776);
ALTER TABLE ONLY public.team_delivery_suspensions ALTER COLUMN operation_id SET (pg_attver=47786776);
ALTER TABLE ONLY public.team_delivery_suspensions ALTER COLUMN draft_checkpoint SET (pg_attver=47786776);
ALTER TABLE ONLY public.team_delivery_suspensions ALTER COLUMN requested_at SET (pg_attver=47786776);
ALTER TABLE ONLY public.team_delivery_suspensions ALTER COLUMN acknowledged_at SET (pg_attver=47786776);
ALTER TABLE ONLY public.team_delivery_suspensions ALTER COLUMN stopped_at SET (pg_attver=47786776);

--
-- Name: team_message_recipients; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.team_message_recipients (
    message_id uuid NOT NULL,
    recipient_id uuid NOT NULL,
    state text DEFAULT 'pending'::text NOT NULL,
    responded_at timestamp with time zone,
    acknowledged_connection uuid,
    delivered_at timestamp with time zone,
    CONSTRAINT team_message_recipients_check CHECK (((state = 'pending'::text) = (responded_at IS NULL))),
    CONSTRAINT team_message_recipients_state_check CHECK ((state = ANY (ARRAY['pending'::text, 'replied'::text, 'acknowledged'::text])))
);
ALTER TABLE ONLY public.team_message_recipients ALTER COLUMN message_id SET (pg_attver=51957152);
ALTER TABLE ONLY public.team_message_recipients ALTER COLUMN recipient_id SET (pg_attver=51957152);
ALTER TABLE ONLY public.team_message_recipients ALTER COLUMN state SET (pg_attver=51957152);
ALTER TABLE ONLY public.team_message_recipients ALTER COLUMN responded_at SET (pg_attver=51957152);
ALTER TABLE ONLY public.team_message_recipients ALTER COLUMN acknowledged_connection SET (pg_attver=54228264);
ALTER TABLE ONLY public.team_message_recipients ALTER COLUMN delivered_at SET (pg_attver=55312776);

--
-- Name: team_messages; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.team_messages (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    org_id uuid NOT NULL,
    project_id uuid NOT NULL,
    sender_id uuid NOT NULL,
    reply_to uuid,
    body text,
    operation_id text NOT NULL,
    digest text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    body_sealed bytea,
    key_version bigint,
    digest_version bigint DEFAULT 0 NOT NULL,
    thread_id uuid,
    media_ids uuid[],
    CONSTRAINT team_messages_body_check CHECK (((char_length(body) >= 1) AND (char_length(body) <= 4000))),
    CONSTRAINT team_messages_digest_check CHECK ((digest ~ '^[0-9a-f]{64}$'::text)),
    CONSTRAINT team_messages_operation_id_check CHECK (((char_length(operation_id) >= 1) AND (char_length(operation_id) <= 128)))
);
ALTER TABLE ONLY public.team_messages ALTER COLUMN id SET (pg_attver=51910168);
ALTER TABLE ONLY public.team_messages ALTER COLUMN org_id SET (pg_attver=51910168);
ALTER TABLE ONLY public.team_messages ALTER COLUMN project_id SET (pg_attver=51910168);
ALTER TABLE ONLY public.team_messages ALTER COLUMN sender_id SET (pg_attver=51910168);
ALTER TABLE ONLY public.team_messages ALTER COLUMN reply_to SET (pg_attver=51910168);
ALTER TABLE ONLY public.team_messages ALTER COLUMN body SET (pg_attver=51910168);
ALTER TABLE ONLY public.team_messages ALTER COLUMN operation_id SET (pg_attver=51910168);
ALTER TABLE ONLY public.team_messages ALTER COLUMN digest SET (pg_attver=51910168);
ALTER TABLE ONLY public.team_messages ALTER COLUMN created_at SET (pg_attver=51910168);
ALTER TABLE ONLY public.team_messages ALTER COLUMN body_sealed SET (pg_attver=52089040);
ALTER TABLE ONLY public.team_messages ALTER COLUMN key_version SET (pg_attver=52089480);
ALTER TABLE ONLY public.team_messages ALTER COLUMN digest_version SET (pg_attver=52114696);
ALTER TABLE ONLY public.team_messages ALTER COLUMN thread_id SET (pg_attver=53449016);
ALTER TABLE ONLY public.team_messages ALTER COLUMN media_ids SET (pg_attver=53449456);

--
-- Name: team_questions; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.team_questions (
    id uuid NOT NULL,
    thread_id uuid NOT NULL,
    operation_id text NOT NULL,
    question text NOT NULL,
    respondent_id uuid NOT NULL,
    answer text,
    answered_by uuid,
    answer_operation text,
    answered_at timestamp with time zone,
    wait_for_answer boolean DEFAULT true NOT NULL
);
ALTER TABLE ONLY public.team_questions ALTER COLUMN id SET (pg_attver=47666200);
ALTER TABLE ONLY public.team_questions ALTER COLUMN thread_id SET (pg_attver=47666200);
ALTER TABLE ONLY public.team_questions ALTER COLUMN operation_id SET (pg_attver=47666200);
ALTER TABLE ONLY public.team_questions ALTER COLUMN question SET (pg_attver=47666200);
ALTER TABLE ONLY public.team_questions ALTER COLUMN respondent_id SET (pg_attver=47666200);
ALTER TABLE ONLY public.team_questions ALTER COLUMN answer SET (pg_attver=47666200);
ALTER TABLE ONLY public.team_questions ALTER COLUMN answered_by SET (pg_attver=47666200);
ALTER TABLE ONLY public.team_questions ALTER COLUMN answer_operation SET (pg_attver=47666200);
ALTER TABLE ONLY public.team_questions ALTER COLUMN answered_at SET (pg_attver=47666200);
ALTER TABLE ONLY public.team_questions ALTER COLUMN wait_for_answer SET (pg_attver=51878928);

--
-- Name: team_validation_runs; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.team_validation_runs (
    thread_id uuid NOT NULL,
    operation_id text NOT NULL,
    generation bigint NOT NULL,
    member_id uuid NOT NULL,
    command jsonb NOT NULL,
    exit_code bigint,
    missing_toolchain text,
    revisions jsonb NOT NULL,
    environment jsonb NOT NULL,
    output_tail text DEFAULT ''::text NOT NULL,
    started_at timestamp with time zone NOT NULL,
    finished_at timestamp with time zone NOT NULL,
    recorded_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT team_validation_runs_check CHECK (((missing_toolchain IS NULL) OR (exit_code IS NULL))),
    CONSTRAINT team_validation_runs_command_check CHECK (((jsonb_typeof(command) = 'array'::text) AND (jsonb_array_length(command) > 0))),
    CONSTRAINT team_validation_runs_revisions_check CHECK ((jsonb_typeof(revisions) = 'object'::text))
);
ALTER TABLE ONLY public.team_validation_runs ALTER COLUMN thread_id SET (pg_attver=50130720);
ALTER TABLE ONLY public.team_validation_runs ALTER COLUMN operation_id SET (pg_attver=50130720);
ALTER TABLE ONLY public.team_validation_runs ALTER COLUMN generation SET (pg_attver=50130720);
ALTER TABLE ONLY public.team_validation_runs ALTER COLUMN member_id SET (pg_attver=50130720);
ALTER TABLE ONLY public.team_validation_runs ALTER COLUMN command SET (pg_attver=50130720);
ALTER TABLE ONLY public.team_validation_runs ALTER COLUMN exit_code SET (pg_attver=50130720);
ALTER TABLE ONLY public.team_validation_runs ALTER COLUMN missing_toolchain SET (pg_attver=50130720);
ALTER TABLE ONLY public.team_validation_runs ALTER COLUMN revisions SET (pg_attver=50130720);
ALTER TABLE ONLY public.team_validation_runs ALTER COLUMN environment SET (pg_attver=50130720);
ALTER TABLE ONLY public.team_validation_runs ALTER COLUMN output_tail SET (pg_attver=50130720);
ALTER TABLE ONLY public.team_validation_runs ALTER COLUMN started_at SET (pg_attver=50130720);
ALTER TABLE ONLY public.team_validation_runs ALTER COLUMN finished_at SET (pg_attver=50130720);
ALTER TABLE ONLY public.team_validation_runs ALTER COLUMN recorded_at SET (pg_attver=50130720);

--
-- Name: team_work; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.team_work (
    thread_id uuid NOT NULL,
    org_id uuid NOT NULL,
    project_id uuid NOT NULL,
    conversation_id uuid NOT NULL,
    actor_id uuid NOT NULL,
    grant_id uuid NOT NULL,
    start_operation text NOT NULL,
    request_sha256 text NOT NULL,
    state text DEFAULT 'queued'::text NOT NULL,
    progress text DEFAULT ''::text NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    workspace_id uuid DEFAULT gen_random_uuid() NOT NULL,
    workspace_observation jsonb,
    scope_binding jsonb,
    agent_principal_id uuid,
    ended_by text,
    coding_agent text
);
ALTER TABLE ONLY public.team_work ALTER COLUMN thread_id SET (pg_attver=47642520);
ALTER TABLE ONLY public.team_work ALTER COLUMN org_id SET (pg_attver=47642520);
ALTER TABLE ONLY public.team_work ALTER COLUMN project_id SET (pg_attver=47642520);
ALTER TABLE ONLY public.team_work ALTER COLUMN conversation_id SET (pg_attver=47642520);
ALTER TABLE ONLY public.team_work ALTER COLUMN actor_id SET (pg_attver=47642520);
ALTER TABLE ONLY public.team_work ALTER COLUMN grant_id SET (pg_attver=47642520);
ALTER TABLE ONLY public.team_work ALTER COLUMN start_operation SET (pg_attver=47642520);
ALTER TABLE ONLY public.team_work ALTER COLUMN request_sha256 SET (pg_attver=47642520);
ALTER TABLE ONLY public.team_work ALTER COLUMN state SET (pg_attver=47642520);
ALTER TABLE ONLY public.team_work ALTER COLUMN progress SET (pg_attver=47642520);
ALTER TABLE ONLY public.team_work ALTER COLUMN updated_at SET (pg_attver=47642520);
ALTER TABLE ONLY public.team_work ALTER COLUMN workspace_id SET (pg_attver=47642520);
ALTER TABLE ONLY public.team_work ALTER COLUMN workspace_observation SET (pg_attver=47642520);
ALTER TABLE ONLY public.team_work ALTER COLUMN scope_binding SET (pg_attver=47642520);
ALTER TABLE ONLY public.team_work ALTER COLUMN agent_principal_id SET (pg_attver=49758976);
ALTER TABLE ONLY public.team_work ALTER COLUMN ended_by SET (pg_attver=52381544);
ALTER TABLE ONLY public.team_work ALTER COLUMN coding_agent SET (pg_attver=54405464);

--
-- Name: team_workspace_bindings; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.team_workspace_bindings (
    id uuid NOT NULL,
    project_id uuid NOT NULL,
    generation bigint NOT NULL,
    sandbox_id text NOT NULL,
    sandbox_name text NOT NULL,
    route_url text NOT NULL,
    state text DEFAULT 'active'::text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    revoked_at timestamp with time zone,
    revoke_reason text,
    application_revision text,
    CONSTRAINT team_workspace_bindings_generation_check CHECK ((generation > 0)),
    CONSTRAINT team_workspace_bindings_state_check CHECK ((state = ANY (ARRAY['active'::text, 'revoked'::text])))
);
ALTER TABLE ONLY public.team_workspace_bindings ALTER COLUMN id SET (pg_attver=47880144);
ALTER TABLE ONLY public.team_workspace_bindings ALTER COLUMN project_id SET (pg_attver=47880144);
ALTER TABLE ONLY public.team_workspace_bindings ALTER COLUMN generation SET (pg_attver=47880144);
ALTER TABLE ONLY public.team_workspace_bindings ALTER COLUMN sandbox_id SET (pg_attver=47880144);
ALTER TABLE ONLY public.team_workspace_bindings ALTER COLUMN sandbox_name SET (pg_attver=47880144);
ALTER TABLE ONLY public.team_workspace_bindings ALTER COLUMN route_url SET (pg_attver=47880144);
ALTER TABLE ONLY public.team_workspace_bindings ALTER COLUMN state SET (pg_attver=47880144);
ALTER TABLE ONLY public.team_workspace_bindings ALTER COLUMN created_at SET (pg_attver=47880144);
ALTER TABLE ONLY public.team_workspace_bindings ALTER COLUMN revoked_at SET (pg_attver=47880144);
ALTER TABLE ONLY public.team_workspace_bindings ALTER COLUMN revoke_reason SET (pg_attver=47880144);
ALTER TABLE ONLY public.team_workspace_bindings ALTER COLUMN application_revision SET (pg_attver=52002216);

--
-- Name: team_workspaces; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.team_workspaces (
    project_id uuid NOT NULL,
    org_id uuid NOT NULL,
    phase text DEFAULT 'requested'::text NOT NULL,
    generation bigint DEFAULT 0 NOT NULL,
    sandbox_id text,
    sandbox_name text,
    route_url text,
    lost_reason text,
    replaced_sandbox_ids text[] DEFAULT '{}'::text[] NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    last_activity_at timestamp with time zone DEFAULT now() NOT NULL,
    wake_requested_at timestamp with time zone,
    suspended_at timestamp with time zone,
    agent_principal_id uuid,
    provider_revision bigint DEFAULT 1 NOT NULL,
    applied_provider_revision bigint DEFAULT 0 NOT NULL,
    start_failure_class text,
    start_failed_at timestamp with time zone,
    start_retry_at timestamp with time zone,
    start_attempt_at timestamp with time zone,
    CONSTRAINT team_workspaces_phase_check CHECK ((phase = ANY (ARRAY['requested'::text, 'starting'::text, 'active'::text, 'idle'::text, 'stopping'::text, 'suspended'::text, 'lost'::text])))
);
ALTER TABLE ONLY public.team_workspaces ALTER COLUMN project_id SET (pg_attver=47857544);
ALTER TABLE ONLY public.team_workspaces ALTER COLUMN org_id SET (pg_attver=47857544);
ALTER TABLE ONLY public.team_workspaces ALTER COLUMN phase SET (pg_attver=47857544);
ALTER TABLE ONLY public.team_workspaces ALTER COLUMN generation SET (pg_attver=47857544);
ALTER TABLE ONLY public.team_workspaces ALTER COLUMN sandbox_id SET (pg_attver=47857544);
ALTER TABLE ONLY public.team_workspaces ALTER COLUMN sandbox_name SET (pg_attver=47857544);
ALTER TABLE ONLY public.team_workspaces ALTER COLUMN route_url SET (pg_attver=47857544);
ALTER TABLE ONLY public.team_workspaces ALTER COLUMN lost_reason SET (pg_attver=47857544);
ALTER TABLE ONLY public.team_workspaces ALTER COLUMN replaced_sandbox_ids SET (pg_attver=47857544);
ALTER TABLE ONLY public.team_workspaces ALTER COLUMN updated_at SET (pg_attver=47857544);
ALTER TABLE ONLY public.team_workspaces ALTER COLUMN last_activity_at SET (pg_attver=47857544);
ALTER TABLE ONLY public.team_workspaces ALTER COLUMN wake_requested_at SET (pg_attver=47857544);
ALTER TABLE ONLY public.team_workspaces ALTER COLUMN suspended_at SET (pg_attver=47857544);
ALTER TABLE ONLY public.team_workspaces ALTER COLUMN agent_principal_id SET (pg_attver=49763520);
ALTER TABLE ONLY public.team_workspaces ALTER COLUMN provider_revision SET (pg_attver=50229936);
ALTER TABLE ONLY public.team_workspaces ALTER COLUMN applied_provider_revision SET (pg_attver=50231360);
ALTER TABLE ONLY public.team_workspaces ALTER COLUMN start_failure_class SET (pg_attver=51996672);
ALTER TABLE ONLY public.team_workspaces ALTER COLUMN start_failed_at SET (pg_attver=51997184);
ALTER TABLE ONLY public.team_workspaces ALTER COLUMN start_retry_at SET (pg_attver=51997632);
ALTER TABLE ONLY public.team_workspaces ALTER COLUMN start_attempt_at SET (pg_attver=51998080);

--
-- Name: telemetry_alert_deliveries; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.telemetry_alert_deliveries (
    id uuid NOT NULL,
    alert_id uuid NOT NULL,
    revision bigint NOT NULL,
    payload jsonb NOT NULL,
    state text DEFAULT 'pending'::text NOT NULL,
    attempts integer DEFAULT 0 NOT NULL,
    next_attempt_at timestamp with time zone DEFAULT now() NOT NULL,
    lease_id uuid,
    lease_until timestamp with time zone,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT telemetry_alert_deliveries_state_check CHECK ((state = ANY (ARRAY['pending'::text, 'delivered'::text, 'cancelled'::text])))
);
ALTER TABLE ONLY public.telemetry_alert_deliveries ALTER COLUMN id SET (pg_attver=52188248);
ALTER TABLE ONLY public.telemetry_alert_deliveries ALTER COLUMN alert_id SET (pg_attver=52188248);
ALTER TABLE ONLY public.telemetry_alert_deliveries ALTER COLUMN revision SET (pg_attver=52188248);
ALTER TABLE ONLY public.telemetry_alert_deliveries ALTER COLUMN payload SET (pg_attver=52188248);
ALTER TABLE ONLY public.telemetry_alert_deliveries ALTER COLUMN state SET (pg_attver=52188248);
ALTER TABLE ONLY public.telemetry_alert_deliveries ALTER COLUMN attempts SET (pg_attver=52188248);
ALTER TABLE ONLY public.telemetry_alert_deliveries ALTER COLUMN next_attempt_at SET (pg_attver=52188248);
ALTER TABLE ONLY public.telemetry_alert_deliveries ALTER COLUMN lease_id SET (pg_attver=52188248);
ALTER TABLE ONLY public.telemetry_alert_deliveries ALTER COLUMN lease_until SET (pg_attver=52188248);
ALTER TABLE ONLY public.telemetry_alert_deliveries ALTER COLUMN created_at SET (pg_attver=52188248);

--
-- Name: telemetry_alerts; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.telemetry_alerts (
    id uuid NOT NULL,
    actor_id uuid NOT NULL,
    org_id uuid NOT NULL,
    project_id uuid NOT NULL,
    agent_id uuid,
    definition jsonb NOT NULL,
    revision bigint DEFAULT 1 NOT NULL,
    enabled boolean NOT NULL,
    last_evaluated_at timestamp with time zone,
    last_value double precision,
    breached_since timestamp with time zone,
    firing boolean DEFAULT false NOT NULL,
    incident_id uuid,
    lease_id uuid,
    lease_until timestamp with time zone,
    last_delivery_at timestamp with time zone,
    last_delivery_error text,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY public.telemetry_alerts ALTER COLUMN id SET (pg_attver=52147136);
ALTER TABLE ONLY public.telemetry_alerts ALTER COLUMN actor_id SET (pg_attver=52147136);
ALTER TABLE ONLY public.telemetry_alerts ALTER COLUMN org_id SET (pg_attver=52147136);
ALTER TABLE ONLY public.telemetry_alerts ALTER COLUMN project_id SET (pg_attver=52147136);
ALTER TABLE ONLY public.telemetry_alerts ALTER COLUMN agent_id SET (pg_attver=52147136);
ALTER TABLE ONLY public.telemetry_alerts ALTER COLUMN definition SET (pg_attver=52147136);
ALTER TABLE ONLY public.telemetry_alerts ALTER COLUMN revision SET (pg_attver=52147136);
ALTER TABLE ONLY public.telemetry_alerts ALTER COLUMN enabled SET (pg_attver=52147136);
ALTER TABLE ONLY public.telemetry_alerts ALTER COLUMN last_evaluated_at SET (pg_attver=52147136);
ALTER TABLE ONLY public.telemetry_alerts ALTER COLUMN last_value SET (pg_attver=52147136);
ALTER TABLE ONLY public.telemetry_alerts ALTER COLUMN breached_since SET (pg_attver=52147136);
ALTER TABLE ONLY public.telemetry_alerts ALTER COLUMN firing SET (pg_attver=52147136);
ALTER TABLE ONLY public.telemetry_alerts ALTER COLUMN incident_id SET (pg_attver=52147136);
ALTER TABLE ONLY public.telemetry_alerts ALTER COLUMN lease_id SET (pg_attver=52147136);
ALTER TABLE ONLY public.telemetry_alerts ALTER COLUMN lease_until SET (pg_attver=52147136);
ALTER TABLE ONLY public.telemetry_alerts ALTER COLUMN last_delivery_at SET (pg_attver=52147136);
ALTER TABLE ONLY public.telemetry_alerts ALTER COLUMN last_delivery_error SET (pg_attver=52147136);
ALTER TABLE ONLY public.telemetry_alerts ALTER COLUMN created_at SET (pg_attver=52147136);
ALTER TABLE ONLY public.telemetry_alerts ALTER COLUMN updated_at SET (pg_attver=52147136);

--
-- Name: thread_activity; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.thread_activity (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    org_id uuid NOT NULL,
    project_id uuid,
    thread_id uuid,
    actor_id uuid,
    kind text NOT NULL,
    subject_kind text,
    subject_id text,
    addressed uuid[] DEFAULT '{}'::uuid[] NOT NULL,
    body text,
    data jsonb DEFAULT '{}'::jsonb NOT NULL,
    operation_id text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT thread_activity_body_check CHECK (((char_length(body) >= 1) AND (char_length(body) <= 4000))),
    CONSTRAINT thread_activity_check CHECK (((thread_id IS NOT NULL) OR (subject_kind = 'document'::text))),
    CONSTRAINT thread_activity_check1 CHECK (((subject_kind IS NULL) = (subject_id IS NULL))),
    CONSTRAINT thread_activity_operation_id_check CHECK (((char_length(operation_id) >= 1) AND (char_length(operation_id) <= 200))),
    CONSTRAINT thread_activity_subject_id_check CHECK (((char_length(subject_id) >= 1) AND (char_length(subject_id) <= 200)))
);
ALTER TABLE ONLY public.thread_activity ALTER COLUMN id SET (pg_attver=53363616);
ALTER TABLE ONLY public.thread_activity ALTER COLUMN org_id SET (pg_attver=53363616);
ALTER TABLE ONLY public.thread_activity ALTER COLUMN project_id SET (pg_attver=53363616);
ALTER TABLE ONLY public.thread_activity ALTER COLUMN thread_id SET (pg_attver=53363616);
ALTER TABLE ONLY public.thread_activity ALTER COLUMN actor_id SET (pg_attver=53363616);
ALTER TABLE ONLY public.thread_activity ALTER COLUMN kind SET (pg_attver=53363616);
ALTER TABLE ONLY public.thread_activity ALTER COLUMN subject_kind SET (pg_attver=53363616);
ALTER TABLE ONLY public.thread_activity ALTER COLUMN subject_id SET (pg_attver=53363616);
ALTER TABLE ONLY public.thread_activity ALTER COLUMN addressed SET (pg_attver=53363616);
ALTER TABLE ONLY public.thread_activity ALTER COLUMN body SET (pg_attver=53363616);
ALTER TABLE ONLY public.thread_activity ALTER COLUMN data SET (pg_attver=53363616);
ALTER TABLE ONLY public.thread_activity ALTER COLUMN operation_id SET (pg_attver=53363616);
ALTER TABLE ONLY public.thread_activity ALTER COLUMN created_at SET (pg_attver=53363616);

--
-- Name: thread_branch_heads; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.thread_branch_heads (
    thread_id uuid NOT NULL,
    repository_id uuid NOT NULL,
    full_name text NOT NULL,
    head_sha text DEFAULT ''::text NOT NULL,
    ahead boolean NOT NULL,
    refs_version bigint NOT NULL,
    checked_at timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY public.thread_branch_heads ALTER COLUMN thread_id SET (pg_attver=53966144);
ALTER TABLE ONLY public.thread_branch_heads ALTER COLUMN repository_id SET (pg_attver=53966144);
ALTER TABLE ONLY public.thread_branch_heads ALTER COLUMN full_name SET (pg_attver=53966144);
ALTER TABLE ONLY public.thread_branch_heads ALTER COLUMN head_sha SET (pg_attver=53966144);
ALTER TABLE ONLY public.thread_branch_heads ALTER COLUMN ahead SET (pg_attver=53966144);
ALTER TABLE ONLY public.thread_branch_heads ALTER COLUMN refs_version SET (pg_attver=53966144);
ALTER TABLE ONLY public.thread_branch_heads ALTER COLUMN checked_at SET (pg_attver=53966144);

--
-- Name: thread_closeouts; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.thread_closeouts (
    thread_id uuid NOT NULL,
    kind text NOT NULL,
    reason text,
    set_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT thread_closeouts_check CHECK (((kind = 'done'::text) OR (reason IS NOT NULL))),
    CONSTRAINT thread_closeouts_kind_check CHECK ((kind = ANY (ARRAY['done'::text, 'more_coming'::text]))),
    CONSTRAINT thread_closeouts_reason_check CHECK (((reason IS NULL) OR ((char_length(reason) >= 1) AND (char_length(reason) <= 500))))
);
ALTER TABLE ONLY public.thread_closeouts ALTER COLUMN thread_id SET (pg_attver=53988328);
ALTER TABLE ONLY public.thread_closeouts ALTER COLUMN kind SET (pg_attver=53988328);
ALTER TABLE ONLY public.thread_closeouts ALTER COLUMN reason SET (pg_attver=53988328);
ALTER TABLE ONLY public.thread_closeouts ALTER COLUMN set_at SET (pg_attver=53988328);

--
-- Name: thread_closures; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.thread_closures (
    thread_id uuid NOT NULL,
    state text NOT NULL,
    reason text,
    replaced_by uuid,
    note text,
    set_by uuid,
    set_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT thread_closures_check CHECK (((state = 'closed'::text) = (reason IS NOT NULL))),
    CONSTRAINT thread_closures_check1 CHECK (((replaced_by IS NULL) OR (reason = 'replaced'::text))),
    CONSTRAINT thread_closures_note_check CHECK (((note IS NULL) OR ((char_length(note) >= 1) AND (char_length(note) <= 500)))),
    CONSTRAINT thread_closures_reason_check CHECK ((reason = ANY (ARRAY['finished'::text, 'replaced'::text, 'dropped'::text]))),
    CONSTRAINT thread_closures_state_check CHECK ((state = ANY (ARRAY['closed'::text, 'reopened'::text])))
);
ALTER TABLE ONLY public.thread_closures ALTER COLUMN thread_id SET (pg_attver=54106624);
ALTER TABLE ONLY public.thread_closures ALTER COLUMN state SET (pg_attver=54106624);
ALTER TABLE ONLY public.thread_closures ALTER COLUMN reason SET (pg_attver=54106624);
ALTER TABLE ONLY public.thread_closures ALTER COLUMN replaced_by SET (pg_attver=54106624);
ALTER TABLE ONLY public.thread_closures ALTER COLUMN note SET (pg_attver=54106624);
ALTER TABLE ONLY public.thread_closures ALTER COLUMN set_by SET (pg_attver=54106624);
ALTER TABLE ONLY public.thread_closures ALTER COLUMN set_at SET (pg_attver=54106624);

--
-- Name: thread_external_changes; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.thread_external_changes (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    project_id uuid NOT NULL,
    thread_id uuid NOT NULL,
    provider text NOT NULL,
    external_repository_id text NOT NULL,
    external_change_id text NOT NULL,
    raised_by uuid NOT NULL,
    description text,
    operation_id uuid NOT NULL,
    merged_at timestamp with time zone,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    closed_at timestamp with time zone,
    CONSTRAINT thread_external_changes_description_check CHECK ((char_length(description) <= 1000)),
    CONSTRAINT thread_external_changes_external_change_id_check CHECK (((char_length(external_change_id) >= 1) AND (char_length(external_change_id) <= 64))),
    CONSTRAINT thread_external_changes_external_repository_id_check CHECK (((char_length(external_repository_id) >= 1) AND (char_length(external_repository_id) <= 256))),
    CONSTRAINT thread_external_changes_provider_check CHECK (((char_length(provider) >= 1) AND (char_length(provider) <= 32)))
);
ALTER TABLE ONLY public.thread_external_changes ALTER COLUMN id SET (pg_attver=55046080);
ALTER TABLE ONLY public.thread_external_changes ALTER COLUMN project_id SET (pg_attver=55046080);
ALTER TABLE ONLY public.thread_external_changes ALTER COLUMN thread_id SET (pg_attver=55046080);
ALTER TABLE ONLY public.thread_external_changes ALTER COLUMN provider SET (pg_attver=55046080);
ALTER TABLE ONLY public.thread_external_changes ALTER COLUMN external_repository_id SET (pg_attver=55046080);
ALTER TABLE ONLY public.thread_external_changes ALTER COLUMN external_change_id SET (pg_attver=55046080);
ALTER TABLE ONLY public.thread_external_changes ALTER COLUMN raised_by SET (pg_attver=55046080);
ALTER TABLE ONLY public.thread_external_changes ALTER COLUMN description SET (pg_attver=55046080);
ALTER TABLE ONLY public.thread_external_changes ALTER COLUMN operation_id SET (pg_attver=55046080);
ALTER TABLE ONLY public.thread_external_changes ALTER COLUMN merged_at SET (pg_attver=55046080);
ALTER TABLE ONLY public.thread_external_changes ALTER COLUMN created_at SET (pg_attver=55046080);
ALTER TABLE ONLY public.thread_external_changes ALTER COLUMN updated_at SET (pg_attver=55046080);
ALTER TABLE ONLY public.thread_external_changes ALTER COLUMN closed_at SET (pg_attver=55094168);

--
-- Name: thread_idle_notices; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.thread_idle_notices (
    thread_id uuid NOT NULL,
    recipient_id uuid NOT NULL,
    notified_at timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY public.thread_idle_notices ALTER COLUMN thread_id SET (pg_attver=54016560);
ALTER TABLE ONLY public.thread_idle_notices ALTER COLUMN recipient_id SET (pg_attver=54016560);
ALTER TABLE ONLY public.thread_idle_notices ALTER COLUMN notified_at SET (pg_attver=54016560);

--
-- Name: thread_knowledge_fetches; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.thread_knowledge_fetches (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    thread_id uuid NOT NULL,
    generation bigint NOT NULL,
    kind text NOT NULL,
    target text NOT NULL,
    document_id uuid,
    revision uuid,
    results bigint,
    at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT thread_knowledge_fetches_generation_check CHECK ((generation > 0)),
    CONSTRAINT thread_knowledge_fetches_kind_check CHECK ((kind = ANY (ARRAY['opened'::text, 'searched'::text, 'read'::text, 'search'::text, 'words'::text, 'failed'::text]))),
    CONSTRAINT thread_knowledge_fetches_results_check CHECK ((results >= 0)),
    CONSTRAINT thread_knowledge_fetches_target_check CHECK (((char_length(target) >= 1) AND (char_length(target) <= 1000)))
);
ALTER TABLE ONLY public.thread_knowledge_fetches ALTER COLUMN id SET (pg_attver=54262560);
ALTER TABLE ONLY public.thread_knowledge_fetches ALTER COLUMN thread_id SET (pg_attver=54262560);
ALTER TABLE ONLY public.thread_knowledge_fetches ALTER COLUMN generation SET (pg_attver=54262560);
ALTER TABLE ONLY public.thread_knowledge_fetches ALTER COLUMN kind SET (pg_attver=54262560);
ALTER TABLE ONLY public.thread_knowledge_fetches ALTER COLUMN target SET (pg_attver=54262560);
ALTER TABLE ONLY public.thread_knowledge_fetches ALTER COLUMN document_id SET (pg_attver=54262560);
ALTER TABLE ONLY public.thread_knowledge_fetches ALTER COLUMN revision SET (pg_attver=54262560);
ALTER TABLE ONLY public.thread_knowledge_fetches ALTER COLUMN results SET (pg_attver=54262560);
ALTER TABLE ONLY public.thread_knowledge_fetches ALTER COLUMN at SET (pg_attver=54262560);

--
-- Name: thread_lesson_triggers; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.thread_lesson_triggers (
    thread_id uuid NOT NULL,
    project_id uuid NOT NULL,
    document_id uuid NOT NULL,
    kind text NOT NULL,
    via text NOT NULL,
    path text DEFAULT ''::text NOT NULL,
    title text DEFAULT ''::text NOT NULL,
    actor_id uuid,
    times bigint DEFAULT 1 NOT NULL,
    first_at timestamp with time zone DEFAULT now() NOT NULL,
    last_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT thread_lesson_triggers_check CHECK ((((kind = 'served'::text) AND (via = ANY (ARRAY['trigger:error'::text, 'trigger:path'::text]))) OR ((kind = 'recovered'::text) AND (via = ANY (ARRAY['delivery'::text, 'local'::text]))))),
    CONSTRAINT thread_lesson_triggers_path_check CHECK ((char_length(path) <= 512)),
    CONSTRAINT thread_lesson_triggers_times_check CHECK ((times > 0)),
    CONSTRAINT thread_lesson_triggers_title_check CHECK ((char_length(title) <= 500))
);
ALTER TABLE ONLY public.thread_lesson_triggers ALTER COLUMN thread_id SET (pg_attver=55378776);
ALTER TABLE ONLY public.thread_lesson_triggers ALTER COLUMN project_id SET (pg_attver=55378776);
ALTER TABLE ONLY public.thread_lesson_triggers ALTER COLUMN document_id SET (pg_attver=55378776);
ALTER TABLE ONLY public.thread_lesson_triggers ALTER COLUMN kind SET (pg_attver=55378776);
ALTER TABLE ONLY public.thread_lesson_triggers ALTER COLUMN via SET (pg_attver=55378776);
ALTER TABLE ONLY public.thread_lesson_triggers ALTER COLUMN path SET (pg_attver=55378776);
ALTER TABLE ONLY public.thread_lesson_triggers ALTER COLUMN title SET (pg_attver=55378776);
ALTER TABLE ONLY public.thread_lesson_triggers ALTER COLUMN actor_id SET (pg_attver=55378776);
ALTER TABLE ONLY public.thread_lesson_triggers ALTER COLUMN times SET (pg_attver=55378776);
ALTER TABLE ONLY public.thread_lesson_triggers ALTER COLUMN first_at SET (pg_attver=55378776);
ALTER TABLE ONLY public.thread_lesson_triggers ALTER COLUMN last_at SET (pg_attver=55378776);

--
-- Name: thread_lesson_uses; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.thread_lesson_uses (
    thread_id uuid NOT NULL,
    project_id uuid NOT NULL,
    document_id uuid NOT NULL,
    kind text NOT NULL,
    via text NOT NULL,
    path text DEFAULT ''::text NOT NULL,
    title text DEFAULT ''::text NOT NULL,
    actor_id uuid,
    times bigint DEFAULT 1 NOT NULL,
    first_at timestamp with time zone DEFAULT now() NOT NULL,
    last_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT thread_lesson_uses_check CHECK ((((kind = 'served'::text) AND (via = ANY (ARRAY['binding'::text, 'guidance'::text]))) OR ((kind = 'opened'::text) AND (via = ANY (ARRAY['delivery'::text, 'local'::text]))) OR ((kind = 'cited'::text) AND (via = 'thread'::text)))),
    CONSTRAINT thread_lesson_uses_path_check CHECK ((char_length(path) <= 512)),
    CONSTRAINT thread_lesson_uses_times_check CHECK ((times > 0)),
    CONSTRAINT thread_lesson_uses_title_check CHECK ((char_length(title) <= 500))
);
ALTER TABLE ONLY public.thread_lesson_uses ALTER COLUMN thread_id SET (pg_attver=54562912);
ALTER TABLE ONLY public.thread_lesson_uses ALTER COLUMN project_id SET (pg_attver=54562912);
ALTER TABLE ONLY public.thread_lesson_uses ALTER COLUMN document_id SET (pg_attver=54562912);
ALTER TABLE ONLY public.thread_lesson_uses ALTER COLUMN kind SET (pg_attver=54562912);
ALTER TABLE ONLY public.thread_lesson_uses ALTER COLUMN via SET (pg_attver=54562912);
ALTER TABLE ONLY public.thread_lesson_uses ALTER COLUMN path SET (pg_attver=54562912);
ALTER TABLE ONLY public.thread_lesson_uses ALTER COLUMN title SET (pg_attver=54562912);
ALTER TABLE ONLY public.thread_lesson_uses ALTER COLUMN actor_id SET (pg_attver=54562912);
ALTER TABLE ONLY public.thread_lesson_uses ALTER COLUMN times SET (pg_attver=54562912);
ALTER TABLE ONLY public.thread_lesson_uses ALTER COLUMN first_at SET (pg_attver=54562912);
ALTER TABLE ONLY public.thread_lesson_uses ALTER COLUMN last_at SET (pg_attver=54562912);

--
-- Name: thread_nudges; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.thread_nudges (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    thread_id uuid NOT NULL,
    sender_id uuid NOT NULL,
    recipient_id uuid NOT NULL,
    note text,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT thread_nudges_note_check CHECK (((note IS NULL) OR (char_length(note) <= 500)))
);
ALTER TABLE ONLY public.thread_nudges ALTER COLUMN id SET (pg_attver=53930104);
ALTER TABLE ONLY public.thread_nudges ALTER COLUMN thread_id SET (pg_attver=53930104);
ALTER TABLE ONLY public.thread_nudges ALTER COLUMN sender_id SET (pg_attver=53930104);
ALTER TABLE ONLY public.thread_nudges ALTER COLUMN recipient_id SET (pg_attver=53930104);
ALTER TABLE ONLY public.thread_nudges ALTER COLUMN note SET (pg_attver=53930104);
ALTER TABLE ONLY public.thread_nudges ALTER COLUMN created_at SET (pg_attver=53930104);

--
-- Name: thread_source_bindings; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.thread_source_bindings (
    thread_id uuid NOT NULL,
    project_id uuid NOT NULL,
    repositories jsonb NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    checkout_paths jsonb DEFAULT '{}'::jsonb NOT NULL,
    CONSTRAINT thread_source_bindings_repositories_check CHECK (((jsonb_typeof(repositories) = 'array'::text) AND (jsonb_array_length(repositories) <= 10) AND (octet_length((repositories)::text) <= 65536)))
);
ALTER TABLE ONLY public.thread_source_bindings ALTER COLUMN thread_id SET (pg_attver=50797080);
ALTER TABLE ONLY public.thread_source_bindings ALTER COLUMN project_id SET (pg_attver=50797080);
ALTER TABLE ONLY public.thread_source_bindings ALTER COLUMN repositories SET (pg_attver=50797080);
ALTER TABLE ONLY public.thread_source_bindings ALTER COLUMN created_at SET (pg_attver=50797080);
ALTER TABLE ONLY public.thread_source_bindings ALTER COLUMN checkout_paths SET (pg_attver=51805360);

--
-- Name: thread_status_overrides; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.thread_status_overrides (
    thread_id uuid NOT NULL,
    status text NOT NULL,
    set_by uuid NOT NULL,
    set_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT thread_status_overrides_status_check CHECK ((status = 'closed'::text))
);
ALTER TABLE ONLY public.thread_status_overrides ALTER COLUMN thread_id SET (pg_attver=54032448);
ALTER TABLE ONLY public.thread_status_overrides ALTER COLUMN status SET (pg_attver=54032448);
ALTER TABLE ONLY public.thread_status_overrides ALTER COLUMN set_by SET (pg_attver=54032448);
ALTER TABLE ONLY public.thread_status_overrides ALTER COLUMN set_at SET (pg_attver=54032448);

--
-- Name: thread_subscriptions; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.thread_subscriptions (
    thread_id uuid NOT NULL,
    member_id uuid NOT NULL,
    org_id uuid NOT NULL,
    subscribed boolean DEFAULT true NOT NULL,
    reason text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT thread_subscriptions_reason_check CHECK (((char_length(reason) >= 1) AND (char_length(reason) <= 40)))
);
ALTER TABLE ONLY public.thread_subscriptions ALTER COLUMN thread_id SET (pg_attver=53420704);
ALTER TABLE ONLY public.thread_subscriptions ALTER COLUMN member_id SET (pg_attver=53420704);
ALTER TABLE ONLY public.thread_subscriptions ALTER COLUMN org_id SET (pg_attver=53420704);
ALTER TABLE ONLY public.thread_subscriptions ALTER COLUMN subscribed SET (pg_attver=53420704);
ALTER TABLE ONLY public.thread_subscriptions ALTER COLUMN reason SET (pg_attver=53420704);
ALTER TABLE ONLY public.thread_subscriptions ALTER COLUMN created_at SET (pg_attver=53420704);
ALTER TABLE ONLY public.thread_subscriptions ALTER COLUMN updated_at SET (pg_attver=53420704);

--
-- Name: users; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.users (
    id uuid NOT NULL,
    google_subject text,
    email text,
    name text NOT NULL,
    active boolean DEFAULT true NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    preferred_coding_agent text
);
ALTER TABLE ONLY public.users ALTER COLUMN id SET (pg_attver=45609392);
ALTER TABLE ONLY public.users ALTER COLUMN google_subject SET (pg_attver=45609392);
ALTER TABLE ONLY public.users ALTER COLUMN email SET (pg_attver=45609392);
ALTER TABLE ONLY public.users ALTER COLUMN name SET (pg_attver=45609392);
ALTER TABLE ONLY public.users ALTER COLUMN active SET (pg_attver=45609392);
ALTER TABLE ONLY public.users ALTER COLUMN created_at SET (pg_attver=45609392);
ALTER TABLE ONLY public.users ALTER COLUMN preferred_coding_agent SET (pg_attver=54402928);

--
-- Name: vocabulary_changes; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.vocabulary_changes (
    id uuid NOT NULL,
    org_id uuid NOT NULL,
    project_id uuid NOT NULL,
    run_id uuid,
    term_id uuid NOT NULL,
    operation text NOT NULL,
    origin text NOT NULL,
    summary jsonb NOT NULL,
    evidence_refs text[] DEFAULT '{}'::text[] NOT NULL,
    before_revision uuid,
    revision uuid NOT NULL,
    actor_id uuid NOT NULL,
    undone_at timestamp with time zone,
    undone_by uuid,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT vocabulary_changes_operation_check CHECK ((operation = ANY (ARRAY['create'::text, 'revise'::text, 'merge'::text, 'retire'::text, 'drop_anchor'::text, 'resolve_clash'::text, 'correct'::text, 'seed'::text, 'undo'::text, 'not_a_term'::text]))),
    CONSTRAINT vocabulary_changes_origin_check CHECK ((origin = ANY (ARRAY['seed'::text, 'learned'::text, 'human'::text])))
);
ALTER TABLE ONLY public.vocabulary_changes ALTER COLUMN id SET (pg_attver=51127160);
ALTER TABLE ONLY public.vocabulary_changes ALTER COLUMN org_id SET (pg_attver=51127160);
ALTER TABLE ONLY public.vocabulary_changes ALTER COLUMN project_id SET (pg_attver=51127160);
ALTER TABLE ONLY public.vocabulary_changes ALTER COLUMN run_id SET (pg_attver=51127160);
ALTER TABLE ONLY public.vocabulary_changes ALTER COLUMN term_id SET (pg_attver=51127160);
ALTER TABLE ONLY public.vocabulary_changes ALTER COLUMN operation SET (pg_attver=51127160);
ALTER TABLE ONLY public.vocabulary_changes ALTER COLUMN origin SET (pg_attver=51127160);
ALTER TABLE ONLY public.vocabulary_changes ALTER COLUMN summary SET (pg_attver=51127160);
ALTER TABLE ONLY public.vocabulary_changes ALTER COLUMN evidence_refs SET (pg_attver=51127160);
ALTER TABLE ONLY public.vocabulary_changes ALTER COLUMN before_revision SET (pg_attver=51127160);
ALTER TABLE ONLY public.vocabulary_changes ALTER COLUMN revision SET (pg_attver=51127160);
ALTER TABLE ONLY public.vocabulary_changes ALTER COLUMN actor_id SET (pg_attver=51127160);
ALTER TABLE ONLY public.vocabulary_changes ALTER COLUMN undone_at SET (pg_attver=51127160);
ALTER TABLE ONLY public.vocabulary_changes ALTER COLUMN undone_by SET (pg_attver=51127160);
ALTER TABLE ONLY public.vocabulary_changes ALTER COLUMN created_at SET (pg_attver=51127160);

--
-- Name: vocabulary_evidence; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.vocabulary_evidence (
    id uuid NOT NULL,
    org_id uuid NOT NULL,
    project_id uuid NOT NULL,
    source text NOT NULL,
    reference text NOT NULL,
    private boolean DEFAULT false NOT NULL,
    author_id uuid,
    excerpt text,
    digest text NOT NULL,
    state text DEFAULT 'pending'::text NOT NULL,
    run_id uuid,
    attempts bigint DEFAULT 0 NOT NULL,
    captured_at timestamp with time zone DEFAULT now() NOT NULL,
    expires_at timestamp with time zone NOT NULL,
    CONSTRAINT vocabulary_evidence_excerpt_check CHECK (((excerpt IS NULL) OR (length(excerpt) <= 4000))),
    CONSTRAINT vocabulary_evidence_reference_check CHECK (((length(reference) >= 1) AND (length(reference) <= 512))),
    CONSTRAINT vocabulary_evidence_source_check CHECK ((source = ANY (ARRAY['thread'::text, 'personal'::text, 'inventory'::text, 'knowledge'::text, 'question'::text, 'delivery'::text, 'correction'::text]))),
    CONSTRAINT vocabulary_evidence_state_check CHECK ((state = ANY (ARRAY['pending'::text, 'claimed'::text, 'settled'::text, 'expired'::text, 'revoked'::text, 'held'::text])))
);
ALTER TABLE ONLY public.vocabulary_evidence ALTER COLUMN id SET (pg_attver=51039000);
ALTER TABLE ONLY public.vocabulary_evidence ALTER COLUMN org_id SET (pg_attver=51039000);
ALTER TABLE ONLY public.vocabulary_evidence ALTER COLUMN project_id SET (pg_attver=51039000);
ALTER TABLE ONLY public.vocabulary_evidence ALTER COLUMN source SET (pg_attver=51039000);
ALTER TABLE ONLY public.vocabulary_evidence ALTER COLUMN reference SET (pg_attver=51039000);
ALTER TABLE ONLY public.vocabulary_evidence ALTER COLUMN private SET (pg_attver=51039000);
ALTER TABLE ONLY public.vocabulary_evidence ALTER COLUMN author_id SET (pg_attver=51039000);
ALTER TABLE ONLY public.vocabulary_evidence ALTER COLUMN excerpt SET (pg_attver=51039000);
ALTER TABLE ONLY public.vocabulary_evidence ALTER COLUMN digest SET (pg_attver=51039000);
ALTER TABLE ONLY public.vocabulary_evidence ALTER COLUMN state SET (pg_attver=51039000);
ALTER TABLE ONLY public.vocabulary_evidence ALTER COLUMN run_id SET (pg_attver=51039000);
ALTER TABLE ONLY public.vocabulary_evidence ALTER COLUMN attempts SET (pg_attver=51039000);
ALTER TABLE ONLY public.vocabulary_evidence ALTER COLUMN captured_at SET (pg_attver=51039000);
ALTER TABLE ONLY public.vocabulary_evidence ALTER COLUMN expires_at SET (pg_attver=51039000);

--
-- Name: vocabulary_inventories; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.vocabulary_inventories (
    project_id uuid NOT NULL,
    repo text NOT NULL,
    commit_id text NOT NULL,
    object_ref jsonb NOT NULL,
    sha256 text NOT NULL,
    anchors bigint NOT NULL,
    incomplete text[] DEFAULT '{}'::text[] NOT NULL,
    scanned_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT vocabulary_inventories_anchors_check CHECK ((anchors >= 0)),
    CONSTRAINT vocabulary_inventories_commit_id_check CHECK (((length(commit_id) >= 1) AND (length(commit_id) <= 128))),
    CONSTRAINT vocabulary_inventories_repo_check CHECK (((length(repo) >= 1) AND (length(repo) <= 256))),
    CONSTRAINT vocabulary_inventories_sha256_check CHECK ((sha256 ~ '^[0-9a-f]{64}$'::text))
);
ALTER TABLE ONLY public.vocabulary_inventories ALTER COLUMN project_id SET (pg_attver=51004240);
ALTER TABLE ONLY public.vocabulary_inventories ALTER COLUMN repo SET (pg_attver=51004240);
ALTER TABLE ONLY public.vocabulary_inventories ALTER COLUMN commit_id SET (pg_attver=51004240);
ALTER TABLE ONLY public.vocabulary_inventories ALTER COLUMN object_ref SET (pg_attver=51004240);
ALTER TABLE ONLY public.vocabulary_inventories ALTER COLUMN sha256 SET (pg_attver=51004240);
ALTER TABLE ONLY public.vocabulary_inventories ALTER COLUMN anchors SET (pg_attver=51004240);
ALTER TABLE ONLY public.vocabulary_inventories ALTER COLUMN incomplete SET (pg_attver=51004240);
ALTER TABLE ONLY public.vocabulary_inventories ALTER COLUMN scanned_at SET (pg_attver=51004240);

--
-- Name: vocabulary_runs; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.vocabulary_runs (
    id uuid NOT NULL,
    org_id uuid NOT NULL,
    project_id uuid NOT NULL,
    mode text NOT NULL,
    actor_id uuid NOT NULL,
    area text,
    state text NOT NULL,
    lease_until timestamp with time zone NOT NULL,
    snapshot_revision uuid,
    inventory jsonb DEFAULT '[]'::jsonb NOT NULL,
    suppression_count bigint DEFAULT 0 NOT NULL,
    evidence_ids uuid[] DEFAULT '{}'::uuid[] NOT NULL,
    review_ids uuid[] DEFAULT '{}'::uuid[] NOT NULL,
    conversation_id uuid,
    dispatch_operation text,
    proposal_sha256 text,
    outcome jsonb,
    error text,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT vocabulary_runs_mode_check CHECK ((mode = ANY (ARRAY['learn'::text, 'review'::text, 'bootstrap'::text]))),
    CONSTRAINT vocabulary_runs_state_check CHECK ((state = ANY (ARRAY['proposing'::text, 'applied'::text, 'no_change'::text, 'rejected'::text, 'stale'::text, 'expired'::text, 'failed'::text])))
);
ALTER TABLE ONLY public.vocabulary_runs ALTER COLUMN id SET (pg_attver=51167288);
ALTER TABLE ONLY public.vocabulary_runs ALTER COLUMN org_id SET (pg_attver=51167288);
ALTER TABLE ONLY public.vocabulary_runs ALTER COLUMN project_id SET (pg_attver=51167288);
ALTER TABLE ONLY public.vocabulary_runs ALTER COLUMN mode SET (pg_attver=51167288);
ALTER TABLE ONLY public.vocabulary_runs ALTER COLUMN actor_id SET (pg_attver=51167288);
ALTER TABLE ONLY public.vocabulary_runs ALTER COLUMN area SET (pg_attver=51167288);
ALTER TABLE ONLY public.vocabulary_runs ALTER COLUMN state SET (pg_attver=51167288);
ALTER TABLE ONLY public.vocabulary_runs ALTER COLUMN lease_until SET (pg_attver=51167288);
ALTER TABLE ONLY public.vocabulary_runs ALTER COLUMN snapshot_revision SET (pg_attver=51167288);
ALTER TABLE ONLY public.vocabulary_runs ALTER COLUMN inventory SET (pg_attver=51167288);
ALTER TABLE ONLY public.vocabulary_runs ALTER COLUMN suppression_count SET (pg_attver=51167288);
ALTER TABLE ONLY public.vocabulary_runs ALTER COLUMN evidence_ids SET (pg_attver=51167288);
ALTER TABLE ONLY public.vocabulary_runs ALTER COLUMN review_ids SET (pg_attver=51167288);
ALTER TABLE ONLY public.vocabulary_runs ALTER COLUMN conversation_id SET (pg_attver=51167288);
ALTER TABLE ONLY public.vocabulary_runs ALTER COLUMN dispatch_operation SET (pg_attver=51167288);
ALTER TABLE ONLY public.vocabulary_runs ALTER COLUMN proposal_sha256 SET (pg_attver=51167288);
ALTER TABLE ONLY public.vocabulary_runs ALTER COLUMN outcome SET (pg_attver=51167288);
ALTER TABLE ONLY public.vocabulary_runs ALTER COLUMN error SET (pg_attver=51167288);
ALTER TABLE ONLY public.vocabulary_runs ALTER COLUMN created_at SET (pg_attver=51167288);
ALTER TABLE ONLY public.vocabulary_runs ALTER COLUMN updated_at SET (pg_attver=51167288);

--
-- Name: vocabulary_settings; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.vocabulary_settings (
    project_id uuid NOT NULL,
    org_id uuid NOT NULL,
    paused boolean DEFAULT false NOT NULL,
    capture boolean DEFAULT true NOT NULL,
    next_due_at timestamp with time zone DEFAULT now() NOT NULL,
    due_reason text DEFAULT 'schedule'::text NOT NULL,
    review_due_at timestamp with time zone DEFAULT now() NOT NULL,
    reviewed jsonb DEFAULT '{}'::jsonb NOT NULL,
    last_run_at timestamp with time zone,
    bootstrap jsonb DEFAULT '{}'::jsonb NOT NULL,
    capture_failures bigint DEFAULT 0 NOT NULL,
    dropped bigint DEFAULT 0 NOT NULL,
    expired bigint DEFAULT 0 NOT NULL,
    updated_by uuid,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT vocabulary_settings_due_reason_check CHECK ((due_reason = ANY (ARRAY['schedule'::text, 'code'::text, 'bootstrap'::text])))
);
ALTER TABLE ONLY public.vocabulary_settings ALTER COLUMN project_id SET (pg_attver=50961152);
ALTER TABLE ONLY public.vocabulary_settings ALTER COLUMN org_id SET (pg_attver=50961152);
ALTER TABLE ONLY public.vocabulary_settings ALTER COLUMN paused SET (pg_attver=50961152);
ALTER TABLE ONLY public.vocabulary_settings ALTER COLUMN capture SET (pg_attver=50961152);
ALTER TABLE ONLY public.vocabulary_settings ALTER COLUMN next_due_at SET (pg_attver=50961152);
ALTER TABLE ONLY public.vocabulary_settings ALTER COLUMN due_reason SET (pg_attver=50961152);
ALTER TABLE ONLY public.vocabulary_settings ALTER COLUMN review_due_at SET (pg_attver=50961152);
ALTER TABLE ONLY public.vocabulary_settings ALTER COLUMN reviewed SET (pg_attver=50961152);
ALTER TABLE ONLY public.vocabulary_settings ALTER COLUMN last_run_at SET (pg_attver=50961152);
ALTER TABLE ONLY public.vocabulary_settings ALTER COLUMN bootstrap SET (pg_attver=50961152);
ALTER TABLE ONLY public.vocabulary_settings ALTER COLUMN capture_failures SET (pg_attver=50961152);
ALTER TABLE ONLY public.vocabulary_settings ALTER COLUMN dropped SET (pg_attver=50961152);
ALTER TABLE ONLY public.vocabulary_settings ALTER COLUMN expired SET (pg_attver=50961152);
ALTER TABLE ONLY public.vocabulary_settings ALTER COLUMN updated_by SET (pg_attver=50961152);
ALTER TABLE ONLY public.vocabulary_settings ALTER COLUMN updated_at SET (pg_attver=50961152);

--
-- Name: vocabulary_suppressions; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.vocabulary_suppressions (
    id uuid NOT NULL,
    org_id uuid NOT NULL,
    project_id uuid NOT NULL,
    term_id uuid,
    reason text NOT NULL,
    digest text NOT NULL,
    word_hashes text[] DEFAULT '{}'::text[] NOT NULL,
    evidence_refs text[] DEFAULT '{}'::text[] NOT NULL,
    actor_id uuid NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT vocabulary_suppressions_reason_check CHECK ((reason = ANY (ARRAY['undo'::text, 'not_a_term'::text, 'correct'::text])))
);
ALTER TABLE ONLY public.vocabulary_suppressions ALTER COLUMN id SET (pg_attver=51090056);
ALTER TABLE ONLY public.vocabulary_suppressions ALTER COLUMN org_id SET (pg_attver=51090056);
ALTER TABLE ONLY public.vocabulary_suppressions ALTER COLUMN project_id SET (pg_attver=51090056);
ALTER TABLE ONLY public.vocabulary_suppressions ALTER COLUMN term_id SET (pg_attver=51090056);
ALTER TABLE ONLY public.vocabulary_suppressions ALTER COLUMN reason SET (pg_attver=51090056);
ALTER TABLE ONLY public.vocabulary_suppressions ALTER COLUMN digest SET (pg_attver=51090056);
ALTER TABLE ONLY public.vocabulary_suppressions ALTER COLUMN word_hashes SET (pg_attver=51090056);
ALTER TABLE ONLY public.vocabulary_suppressions ALTER COLUMN evidence_refs SET (pg_attver=51090056);
ALTER TABLE ONLY public.vocabulary_suppressions ALTER COLUMN actor_id SET (pg_attver=51090056);
ALTER TABLE ONLY public.vocabulary_suppressions ALTER COLUMN created_at SET (pg_attver=51090056);

--
-- Name: web_research_urls; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.web_research_urls (
    conversation_id uuid NOT NULL,
    url text NOT NULL,
    url_hash bytea NOT NULL,
    source text NOT NULL,
    retrieved_at timestamp with time zone,
    title text,
    CONSTRAINT web_research_urls_source_check CHECK ((source = ANY (ARRAY['member'::text, 'search'::text, 'page'::text])))
);
ALTER TABLE ONLY public.web_research_urls ALTER COLUMN conversation_id SET (pg_attver=55152560);
ALTER TABLE ONLY public.web_research_urls ALTER COLUMN url SET (pg_attver=55152560);
ALTER TABLE ONLY public.web_research_urls ALTER COLUMN url_hash SET (pg_attver=55152560);
ALTER TABLE ONLY public.web_research_urls ALTER COLUMN source SET (pg_attver=55152560);
ALTER TABLE ONLY public.web_research_urls ALTER COLUMN retrieved_at SET (pg_attver=55152560);
ALTER TABLE ONLY public.web_research_urls ALTER COLUMN title SET (pg_attver=55152560);

--
-- Name: web_research_usage; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.web_research_usage (
    conversation_id uuid NOT NULL,
    ask_id text NOT NULL,
    searches bigint DEFAULT 0 NOT NULL,
    fetches bigint DEFAULT 0 NOT NULL,
    CONSTRAINT web_research_usage_fetches_check CHECK (((fetches >= 0) AND (fetches <= 40))),
    CONSTRAINT web_research_usage_searches_check CHECK (((searches >= 0) AND (searches <= 20)))
);
ALTER TABLE ONLY public.web_research_usage ALTER COLUMN conversation_id SET (pg_attver=55173104);
ALTER TABLE ONLY public.web_research_usage ALTER COLUMN ask_id SET (pg_attver=55173104);
ALTER TABLE ONLY public.web_research_usage ALTER COLUMN searches SET (pg_attver=55173104);
ALTER TABLE ONLY public.web_research_usage ALTER COLUMN fetches SET (pg_attver=55173104);

--
-- Name: web_search_settings; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.web_search_settings (
    singleton boolean DEFAULT true NOT NULL,
    secret_owner uuid NOT NULL,
    provider text DEFAULT 'auto'::text NOT NULL,
    server_url text,
    secret_ref text,
    CONSTRAINT web_search_settings_provider_check CHECK ((provider = ANY (ARRAY['auto'::text, 'off'::text, 'brave'::text, 'tavily'::text, 'exa'::text, 'searxng'::text, 'builtin'::text]))),
    CONSTRAINT web_search_settings_singleton_check CHECK (singleton)
);
ALTER TABLE ONLY public.web_search_settings ALTER COLUMN singleton SET (pg_attver=55133816);
ALTER TABLE ONLY public.web_search_settings ALTER COLUMN secret_owner SET (pg_attver=55133816);
ALTER TABLE ONLY public.web_search_settings ALTER COLUMN provider SET (pg_attver=55133816);
ALTER TABLE ONLY public.web_search_settings ALTER COLUMN server_url SET (pg_attver=55133816);
ALTER TABLE ONLY public.web_search_settings ALTER COLUMN secret_ref SET (pg_attver=55133816);

--
-- Name: workspace_artifacts; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.workspace_artifacts (
    document_id uuid NOT NULL,
    thread_id uuid NOT NULL,
    kind text DEFAULT 'document'::text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY public.workspace_artifacts ALTER COLUMN document_id SET (pg_attver=46261464);
ALTER TABLE ONLY public.workspace_artifacts ALTER COLUMN thread_id SET (pg_attver=46261464);
ALTER TABLE ONLY public.workspace_artifacts ALTER COLUMN kind SET (pg_attver=46261464);
ALTER TABLE ONLY public.workspace_artifacts ALTER COLUMN created_at SET (pg_attver=46261464);

--
-- Name: workspace_attachments; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.workspace_attachments (
    id uuid NOT NULL,
    org_id uuid NOT NULL,
    thread_id uuid,
    uploader_id uuid NOT NULL,
    message_id uuid,
    name text NOT NULL,
    media_type text NOT NULL,
    size bigint NOT NULL,
    object jsonb NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT workspace_attachments_check CHECK (((message_id IS NULL) OR (thread_id IS NOT NULL))),
    CONSTRAINT workspace_attachments_media_type_check CHECK ((media_type = ANY (ARRAY['image/png'::text, 'image/jpeg'::text, 'image/gif'::text, 'image/webp'::text, 'application/pdf'::text, 'text/plain'::text, 'text/markdown'::text, 'text/csv'::text, 'application/json'::text]))),
    CONSTRAINT workspace_attachments_name_check CHECK (((octet_length(name) >= 1) AND (octet_length(name) <= 255))),
    CONSTRAINT workspace_attachments_size_check CHECK (((size >= 1) AND (size <= 1048576)))
);
ALTER TABLE ONLY public.workspace_attachments ALTER COLUMN id SET (pg_attver=50682848);
ALTER TABLE ONLY public.workspace_attachments ALTER COLUMN org_id SET (pg_attver=50682848);
ALTER TABLE ONLY public.workspace_attachments ALTER COLUMN thread_id SET (pg_attver=50682848);
ALTER TABLE ONLY public.workspace_attachments ALTER COLUMN uploader_id SET (pg_attver=50682848);
ALTER TABLE ONLY public.workspace_attachments ALTER COLUMN message_id SET (pg_attver=50682848);
ALTER TABLE ONLY public.workspace_attachments ALTER COLUMN name SET (pg_attver=50682848);
ALTER TABLE ONLY public.workspace_attachments ALTER COLUMN media_type SET (pg_attver=50682848);
ALTER TABLE ONLY public.workspace_attachments ALTER COLUMN size SET (pg_attver=50682848);
ALTER TABLE ONLY public.workspace_attachments ALTER COLUMN object SET (pg_attver=50682848);
ALTER TABLE ONLY public.workspace_attachments ALTER COLUMN created_at SET (pg_attver=50682848);

--
-- Name: workspace_discussions; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.workspace_discussions (
    id uuid NOT NULL,
    thread_id uuid NOT NULL,
    title text NOT NULL,
    handoff text DEFAULT ''::text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY public.workspace_discussions ALTER COLUMN id SET (pg_attver=46246608);
ALTER TABLE ONLY public.workspace_discussions ALTER COLUMN thread_id SET (pg_attver=46246608);
ALTER TABLE ONLY public.workspace_discussions ALTER COLUMN title SET (pg_attver=46246608);
ALTER TABLE ONLY public.workspace_discussions ALTER COLUMN handoff SET (pg_attver=46246608);
ALTER TABLE ONLY public.workspace_discussions ALTER COLUMN created_at SET (pg_attver=46246608);

--
-- Name: workspace_links; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.workspace_links (
    id uuid NOT NULL,
    thread_id uuid NOT NULL,
    label text NOT NULL,
    url text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY public.workspace_links ALTER COLUMN id SET (pg_attver=46204536);
ALTER TABLE ONLY public.workspace_links ALTER COLUMN thread_id SET (pg_attver=46204536);
ALTER TABLE ONLY public.workspace_links ALTER COLUMN label SET (pg_attver=46204536);
ALTER TABLE ONLY public.workspace_links ALTER COLUMN url SET (pg_attver=46204536);
ALTER TABLE ONLY public.workspace_links ALTER COLUMN created_at SET (pg_attver=46204536);

--
-- Name: workspace_messages; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.workspace_messages (
    id uuid NOT NULL,
    thread_id uuid NOT NULL,
    author_id uuid NOT NULL,
    text text NOT NULL,
    operation_id text NOT NULL,
    context_id uuid,
    provenance jsonb DEFAULT '{}'::jsonb NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY public.workspace_messages ALTER COLUMN id SET (pg_attver=46223448);
ALTER TABLE ONLY public.workspace_messages ALTER COLUMN thread_id SET (pg_attver=46223448);
ALTER TABLE ONLY public.workspace_messages ALTER COLUMN author_id SET (pg_attver=46223448);
ALTER TABLE ONLY public.workspace_messages ALTER COLUMN text SET (pg_attver=46223448);
ALTER TABLE ONLY public.workspace_messages ALTER COLUMN operation_id SET (pg_attver=46223448);
ALTER TABLE ONLY public.workspace_messages ALTER COLUMN context_id SET (pg_attver=46223448);
ALTER TABLE ONLY public.workspace_messages ALTER COLUMN provenance SET (pg_attver=46223448);
ALTER TABLE ONLY public.workspace_messages ALTER COLUMN created_at SET (pg_attver=46223448);

--
-- Name: workspace_pins; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.workspace_pins (
    user_id uuid NOT NULL,
    resource_id uuid NOT NULL,
    thread_id uuid NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY public.workspace_pins ALTER COLUMN user_id SET (pg_attver=46278624);
ALTER TABLE ONLY public.workspace_pins ALTER COLUMN resource_id SET (pg_attver=46278624);
ALTER TABLE ONLY public.workspace_pins ALTER COLUMN thread_id SET (pg_attver=46278624);
ALTER TABLE ONLY public.workspace_pins ALTER COLUMN created_at SET (pg_attver=46278624);

--
-- Name: workspace_questions; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.workspace_questions (
    id uuid NOT NULL,
    thread_id uuid NOT NULL,
    backend_id text,
    version_id text,
    text text NOT NULL,
    assignee_id uuid,
    answer text,
    status text DEFAULT 'open'::text NOT NULL,
    evidence jsonb DEFAULT '{}'::jsonb NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    answered_at timestamp with time zone
);
ALTER TABLE ONLY public.workspace_questions ALTER COLUMN id SET (pg_attver=46310456);
ALTER TABLE ONLY public.workspace_questions ALTER COLUMN thread_id SET (pg_attver=46310456);
ALTER TABLE ONLY public.workspace_questions ALTER COLUMN backend_id SET (pg_attver=46310456);
ALTER TABLE ONLY public.workspace_questions ALTER COLUMN version_id SET (pg_attver=46310456);
ALTER TABLE ONLY public.workspace_questions ALTER COLUMN text SET (pg_attver=46310456);
ALTER TABLE ONLY public.workspace_questions ALTER COLUMN assignee_id SET (pg_attver=46310456);
ALTER TABLE ONLY public.workspace_questions ALTER COLUMN answer SET (pg_attver=46310456);
ALTER TABLE ONLY public.workspace_questions ALTER COLUMN status SET (pg_attver=46310456);
ALTER TABLE ONLY public.workspace_questions ALTER COLUMN evidence SET (pg_attver=46310456);
ALTER TABLE ONLY public.workspace_questions ALTER COLUMN created_at SET (pg_attver=46310456);
ALTER TABLE ONLY public.workspace_questions ALTER COLUMN answered_at SET (pg_attver=46310456);

--
-- Name: workspace_reviews; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.workspace_reviews (
    id uuid NOT NULL,
    thread_id uuid NOT NULL,
    document_id uuid NOT NULL,
    checkpoint_id uuid NOT NULL,
    document_version bigint NOT NULL,
    reviewer_id uuid NOT NULL,
    requested_by uuid NOT NULL,
    status text DEFAULT 'pending'::text NOT NULL,
    comment text DEFAULT ''::text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    decided_at timestamp with time zone,
    CONSTRAINT workspace_reviews_status_check CHECK ((status = ANY (ARRAY['pending'::text, 'approved'::text, 'changes_requested'::text, 'withdrawn'::text, 'cancelled'::text])))
);
ALTER TABLE ONLY public.workspace_reviews ALTER COLUMN id SET (pg_attver=46287256);
ALTER TABLE ONLY public.workspace_reviews ALTER COLUMN thread_id SET (pg_attver=46287256);
ALTER TABLE ONLY public.workspace_reviews ALTER COLUMN document_id SET (pg_attver=46287256);
ALTER TABLE ONLY public.workspace_reviews ALTER COLUMN checkpoint_id SET (pg_attver=46287256);
ALTER TABLE ONLY public.workspace_reviews ALTER COLUMN document_version SET (pg_attver=46287256);
ALTER TABLE ONLY public.workspace_reviews ALTER COLUMN reviewer_id SET (pg_attver=46287256);
ALTER TABLE ONLY public.workspace_reviews ALTER COLUMN requested_by SET (pg_attver=46287256);
ALTER TABLE ONLY public.workspace_reviews ALTER COLUMN status SET (pg_attver=46287256);
ALTER TABLE ONLY public.workspace_reviews ALTER COLUMN comment SET (pg_attver=46287256);
ALTER TABLE ONLY public.workspace_reviews ALTER COLUMN created_at SET (pg_attver=46287256);
ALTER TABLE ONLY public.workspace_reviews ALTER COLUMN decided_at SET (pg_attver=46287256);

--
-- Name: workspace_thread_members; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.workspace_thread_members (
    thread_id uuid NOT NULL,
    user_id uuid NOT NULL,
    role text NOT NULL,
    CONSTRAINT workspace_thread_members_role_check CHECK ((role = ANY (ARRAY['owner'::text, 'reviewer'::text, 'member'::text])))
);
ALTER TABLE ONLY public.workspace_thread_members ALTER COLUMN thread_id SET (pg_attver=46176864);
ALTER TABLE ONLY public.workspace_thread_members ALTER COLUMN user_id SET (pg_attver=46176864);
ALTER TABLE ONLY public.workspace_thread_members ALTER COLUMN role SET (pg_attver=46176864);

--
-- Name: workspace_threads; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.workspace_threads (
    id uuid NOT NULL,
    title text NOT NULL,
    brief text NOT NULL,
    phase text DEFAULT 'discovery'::text NOT NULL,
    revision integer DEFAULT 0 NOT NULL,
    run_id text,
    release_policy text DEFAULT 'auto'::text NOT NULL,
    build_config jsonb DEFAULT '{}'::jsonb NOT NULL,
    follows_from uuid,
    CONSTRAINT workspace_threads_release_policy_check CHECK ((release_policy = ANY (ARRAY['auto'::text, 'hold'::text, 'manual'::text])))
);
ALTER TABLE ONLY public.workspace_threads ALTER COLUMN id SET (pg_attver=46155520);
ALTER TABLE ONLY public.workspace_threads ALTER COLUMN title SET (pg_attver=46155520);
ALTER TABLE ONLY public.workspace_threads ALTER COLUMN brief SET (pg_attver=46155520);
ALTER TABLE ONLY public.workspace_threads ALTER COLUMN phase SET (pg_attver=46155520);
ALTER TABLE ONLY public.workspace_threads ALTER COLUMN revision SET (pg_attver=46155520);
ALTER TABLE ONLY public.workspace_threads ALTER COLUMN run_id SET (pg_attver=46155520);
ALTER TABLE ONLY public.workspace_threads ALTER COLUMN release_policy SET (pg_attver=46155520);
ALTER TABLE ONLY public.workspace_threads ALTER COLUMN build_config SET (pg_attver=46155520);
ALTER TABLE ONLY public.workspace_threads ALTER COLUMN follows_from SET (pg_attver=54143112);

--
-- Name: audit_events id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.audit_events ALTER COLUMN id SET DEFAULT nextval('public.audit_events_id_seq'::regclass);

--
-- Name: authz_invalidation_outbox id; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.authz_invalidation_outbox ALTER COLUMN id SET DEFAULT nextval('public.authz_invalidation_outbox_id_seq'::regclass);

--
-- Name: intelligence_events cursor; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_events ALTER COLUMN cursor SET DEFAULT nextval('public.intelligence_events_cursor_seq'::regclass);

--
-- Name: team_deliveries sequence; Type: DEFAULT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_deliveries ALTER COLUMN sequence SET DEFAULT nextval('public.team_deliveries_sequence_seq'::regclass);

--
-- Name: agent_authorization_codes agent_authorization_codes_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.agent_authorization_codes
    ADD CONSTRAINT agent_authorization_codes_pkey PRIMARY KEY (code_hash);

--
-- Name: agent_connection_projects agent_connection_projects_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.agent_connection_projects
    ADD CONSTRAINT agent_connection_projects_pkey PRIMARY KEY (connection_id, project_id);

--
-- Name: agent_connections agent_connections_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.agent_connections
    ADD CONSTRAINT agent_connections_pkey PRIMARY KEY (id);

--
-- Name: agent_connections agent_connections_token_hash_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.agent_connections
    ADD CONSTRAINT agent_connections_token_hash_key UNIQUE (token_hash);

--
-- Name: agent_conversation_outputs agent_conversation_outputs_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.agent_conversation_outputs
    ADD CONSTRAINT agent_conversation_outputs_pkey PRIMARY KEY (conversation_id, kind, target_id);

--
-- Name: agent_conversations agent_conversations_coding_agent_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.agent_conversations
    ADD CONSTRAINT agent_conversations_coding_agent_check CHECK ((coding_agent = ANY (ARRAY['claude'::text, 'codex'::text, 'cursor'::text]))) NOT VALID;

--
-- Name: agent_conversations agent_conversations_org_id_creator_id_creation_operation_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.agent_conversations
    ADD CONSTRAINT agent_conversations_org_id_creator_id_creation_operation_key UNIQUE (org_id, creator_id, creation_operation);

--
-- Name: agent_conversations agent_conversations_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.agent_conversations
    ADD CONSTRAINT agent_conversations_pkey PRIMARY KEY (id);

--
-- Name: agent_conversations agent_conversations_started_by_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.agent_conversations
    ADD CONSTRAINT agent_conversations_started_by_check CHECK ((started_by = ANY (ARRAY['studio'::text, 'own_agent'::text, 'teammate_agent'::text, 'automation'::text]))) NOT VALID;

--
-- Name: agent_conversations agent_conversations_started_client_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.agent_conversations
    ADD CONSTRAINT agent_conversations_started_client_check CHECK (((started_client IS NULL) OR ((char_length(started_client) >= 1) AND (char_length(started_client) <= 200)))) NOT VALID;

--
-- Name: agent_conversations agent_conversations_title_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.agent_conversations
    ADD CONSTRAINT agent_conversations_title_check CHECK (((title IS NULL) OR ((char_length(title) >= 1) AND (char_length(title) <= 200)))) NOT VALID;

--
-- Name: agent_conversations agent_conversations_title_source_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.agent_conversations
    ADD CONSTRAINT agent_conversations_title_source_check CHECK (((title_source IS NULL) OR (title_source = ANY (ARRAY['person'::text, 'thread'::text, 'document'::text, 'question'::text, 'message'::text, 'ask'::text, 'fallback'::text])))) NOT VALID;

--
-- Name: agent_oauth_registrations agent_oauth_registrations_client_id_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.agent_oauth_registrations
    ADD CONSTRAINT agent_oauth_registrations_client_id_check CHECK ((((client_id ~ '^dcr_[A-Za-z0-9_-]{43}$'::text) AND (fetched_at IS NULL)) OR ((client_id ~ '^https://'::text) AND (char_length(client_id) <= 512) AND (fetched_at IS NOT NULL)))) NOT VALID;

--
-- Name: agent_oauth_registrations agent_oauth_registrations_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.agent_oauth_registrations
    ADD CONSTRAINT agent_oauth_registrations_pkey PRIMARY KEY (client_id);

--
-- Name: agent_principals agent_principals_issuer_subject_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.agent_principals
    ADD CONSTRAINT agent_principals_issuer_subject_key UNIQUE (issuer, subject);

--
-- Name: agent_principals agent_principals_kind_resource_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.agent_principals
    ADD CONSTRAINT agent_principals_kind_resource_id_key UNIQUE (kind, resource_id);

--
-- Name: agent_principals agent_principals_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.agent_principals
    ADD CONSTRAINT agent_principals_pkey PRIMARY KEY (id);

--
-- Name: agent_token_bindings agent_token_bindings_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.agent_token_bindings
    ADD CONSTRAINT agent_token_bindings_pkey PRIMARY KEY (token_sha256, binding_id);

--
-- Name: alert_destinations alert_destinations_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.alert_destinations
    ADD CONSTRAINT alert_destinations_pkey PRIMARY KEY (id);

--
-- Name: app_secrets app_secrets_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.app_secrets
    ADD CONSTRAINT app_secrets_pkey PRIMARY KEY (id);

--
-- Name: audit_events audit_events_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.audit_events
    ADD CONSTRAINT audit_events_pkey PRIMARY KEY (id);

--
-- Name: authz_grant_lineage authz_grant_lineage_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.authz_grant_lineage
    ADD CONSTRAINT authz_grant_lineage_pkey PRIMARY KEY (grant_id);

--
-- Name: authz_grants authz_grants_org_id_resource_id_subject_type_subject_id_rol_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.authz_grants
    ADD CONSTRAINT authz_grants_org_id_resource_id_subject_type_subject_id_rol_key UNIQUE (org_id, resource_id, subject_type, subject_id, role_id, effect, source);

--
-- Name: authz_grants authz_grants_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.authz_grants
    ADD CONSTRAINT authz_grants_pkey PRIMARY KEY (id);

--
-- Name: authz_group_members authz_group_members_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.authz_group_members
    ADD CONSTRAINT authz_group_members_pkey PRIMARY KEY (org_id, group_id, user_id);

--
-- Name: authz_groups authz_groups_org_id_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.authz_groups
    ADD CONSTRAINT authz_groups_org_id_id_key UNIQUE (org_id, id);

--
-- Name: authz_groups authz_groups_org_id_name_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.authz_groups
    ADD CONSTRAINT authz_groups_org_id_name_key UNIQUE (org_id, name);

--
-- Name: authz_groups authz_groups_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.authz_groups
    ADD CONSTRAINT authz_groups_pkey PRIMARY KEY (id);

--
-- Name: authz_invalidation_outbox authz_invalidation_outbox_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.authz_invalidation_outbox
    ADD CONSTRAINT authz_invalidation_outbox_pkey PRIMARY KEY (id);

--
-- Name: authz_roles authz_roles_actions_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.authz_roles
    ADD CONSTRAINT authz_roles_actions_check CHECK (((cardinality(actions) > 0) AND (actions <@ ARRAY['read'::text, 'create'::text, 'comment'::text, 'edit'::text, 'review'::text, 'approve'::text, 'execute'::text, 'release'::text, 'git_read'::text, 'git_write'::text, 'git_merge'::text, 'manage_access'::text, 'manage_org'::text, 'delegate'::text]))) NOT VALID;

--
-- Name: authz_roles authz_roles_org_id_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.authz_roles
    ADD CONSTRAINT authz_roles_org_id_id_key UNIQUE (org_id, id);

--
-- Name: authz_roles authz_roles_org_id_name_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.authz_roles
    ADD CONSTRAINT authz_roles_org_id_name_key UNIQUE (org_id, name);

--
-- Name: authz_roles authz_roles_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.authz_roles
    ADD CONSTRAINT authz_roles_pkey PRIMARY KEY (id);

--
-- Name: backend_acceptances backend_acceptances_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.backend_acceptances
    ADD CONSTRAINT backend_acceptances_pkey PRIMARY KEY (thread_id, operation_id);

--
-- Name: backend_operations backend_operations_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.backend_operations
    ADD CONSTRAINT backend_operations_pkey PRIMARY KEY (org_id, actor_id, operation_id);

--
-- Name: backend_runs backend_runs_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.backend_runs
    ADD CONSTRAINT backend_runs_pkey PRIMARY KEY (thread_id);

--
-- Name: backend_submissions backend_submissions_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.backend_submissions
    ADD CONSTRAINT backend_submissions_pkey PRIMARY KEY (thread_id, actor_id, operation_id);

--
-- Name: browser_bootstraps browser_bootstraps_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.browser_bootstraps
    ADD CONSTRAINT browser_bootstraps_pkey PRIMARY KEY (user_id);

--
-- Name: browser_invitations browser_invitations_google_subject_org_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.browser_invitations
    ADD CONSTRAINT browser_invitations_google_subject_org_id_key UNIQUE (google_subject, org_id);

--
-- Name: browser_invitations browser_invitations_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.browser_invitations
    ADD CONSTRAINT browser_invitations_pkey PRIMARY KEY (id);

--
-- Name: browser_logins browser_logins_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.browser_logins
    ADD CONSTRAINT browser_logins_pkey PRIMARY KEY (state_hash);

--
-- Name: browser_sessions browser_sessions_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.browser_sessions
    ADD CONSTRAINT browser_sessions_pkey PRIMARY KEY (id);

--
-- Name: browser_sessions browser_sessions_session_hash_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.browser_sessions
    ADD CONSTRAINT browser_sessions_session_hash_key UNIQUE (session_hash);

--
-- Name: build_connection_projects build_connection_projects_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.build_connection_projects
    ADD CONSTRAINT build_connection_projects_pkey PRIMARY KEY (connection_id, project_id);

--
-- Name: business_units business_units_org_id_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.business_units
    ADD CONSTRAINT business_units_org_id_id_key UNIQUE (org_id, id);

--
-- Name: business_units business_units_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.business_units
    ADD CONSTRAINT business_units_pkey PRIMARY KEY (id);

--
-- Name: chat_ambient_messages chat_ambient_messages_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_ambient_messages
    ADD CONSTRAINT chat_ambient_messages_pkey PRIMARY KEY (install_id, event_id);

--
-- Name: chat_ambient_settings chat_ambient_settings_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_ambient_settings
    ADD CONSTRAINT chat_ambient_settings_pkey PRIMARY KEY (org_id);

--
-- Name: chat_ask_audiences chat_ask_audiences_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_ask_audiences
    ADD CONSTRAINT chat_ask_audiences_pkey PRIMARY KEY (org_id, actor_id, creation_operation);

--
-- Name: chat_ask_participants chat_ask_participants_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_ask_participants
    ADD CONSTRAINT chat_ask_participants_pkey PRIMARY KEY (install_id, conversation_id, thread_id, external_user_id);

--
-- Name: chat_asks chat_asks_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_asks
    ADD CONSTRAINT chat_asks_pkey PRIMARY KEY (install_id, conversation_id, thread_id);

--
-- Name: chat_channel_notices chat_channel_notices_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_channel_notices
    ADD CONSTRAINT chat_channel_notices_pkey PRIMARY KEY (install_id, conversation_id);

--
-- Name: chat_channels chat_channels_ambient_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.chat_channels
    ADD CONSTRAINT chat_channels_ambient_check CHECK ((ambient = ANY (ARRAY['off'::text, 'shadow'::text, 'on'::text]))) NOT VALID;

--
-- Name: chat_channels chat_channels_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_channels
    ADD CONSTRAINT chat_channels_pkey PRIMARY KEY (install_id, conversation_id);

--
-- Name: chat_decision_labels chat_decision_labels_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_decision_labels
    ADD CONSTRAINT chat_decision_labels_pkey PRIMARY KEY (decision_id);

--
-- Name: chat_decision_providers chat_decision_providers_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_decision_providers
    ADD CONSTRAINT chat_decision_providers_pkey PRIMARY KEY (id);

--
-- Name: chat_decisions chat_decisions_kind_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.chat_decisions
    ADD CONSTRAINT chat_decisions_kind_check CHECK ((kind = ANY (ARRAY['ambient_engagement'::text, 'addressee'::text, 'project_routing'::text, 'feedback'::text]))) NOT VALID;

--
-- Name: chat_decisions chat_decisions_outcome_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.chat_decisions
    ADD CONSTRAINT chat_decisions_outcome_check CHECK ((outcome = ANY (ARRAY['vetoed'::text, 'decided'::text, 'failed'::text, 'cooldown'::text]))) NOT VALID;

--
-- Name: chat_decisions chat_decisions_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_decisions
    ADD CONSTRAINT chat_decisions_pkey PRIMARY KEY (id);

--
-- Name: chat_decisions chat_decisions_suggested_mode_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.chat_decisions
    ADD CONSTRAINT chat_decisions_suggested_mode_check CHECK ((suggested_mode = ANY (ARRAY['reply'::text, 'react'::text, 'stay_silent'::text, 'offer_thread'::text]))) NOT VALID;

--
-- Name: chat_events chat_events_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_events
    ADD CONSTRAINT chat_events_pkey PRIMARY KEY (install_id, event_id);

--
-- Name: chat_installs chat_installs_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_installs
    ADD CONSTRAINT chat_installs_pkey PRIMARY KEY (id);

--
-- Name: chat_intros chat_intros_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_intros
    ADD CONSTRAINT chat_intros_pkey PRIMARY KEY (install_id, external_user_id);

--
-- Name: chat_link_offers chat_link_offers_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_link_offers
    ADD CONSTRAINT chat_link_offers_pkey PRIMARY KEY (token_hash);

--
-- Name: chat_links chat_links_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_links
    ADD CONSTRAINT chat_links_pkey PRIMARY KEY (id);

--
-- Name: chat_mute_notes chat_mute_notes_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_mute_notes
    ADD CONSTRAINT chat_mute_notes_pkey PRIMARY KEY (install_id, conversation_id, thread_id, external_user_id);

--
-- Name: chat_mutes chat_mutes_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_mutes
    ADD CONSTRAINT chat_mutes_pkey PRIMARY KEY (install_id, conversation_id, thread_id);

--
-- Name: chat_project_clarifications chat_project_clarifications_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_project_clarifications
    ADD CONSTRAINT chat_project_clarifications_pkey PRIMARY KEY (install_id, conversation_id, thread_id);

--
-- Name: chat_prompts chat_prompts_kind_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.chat_prompts
    ADD CONSTRAINT chat_prompts_kind_check CHECK ((kind = ANY (ARRAY['thread_question'::text, 'discovery_input'::text, 'message'::text, 'proposal'::text, 'review'::text, 'approval'::text, 'comment_mention'::text, 'overflow'::text, 'relink'::text, 'notice'::text, 'test'::text]))) NOT VALID;

--
-- Name: chat_prompts chat_prompts_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_prompts
    ADD CONSTRAINT chat_prompts_pkey PRIMARY KEY (id);

--
-- Name: chat_quiet chat_quiet_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_quiet
    ADD CONSTRAINT chat_quiet_pkey PRIMARY KEY (install_id, external_user_id);

--
-- Name: chat_setups chat_setups_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_setups
    ADD CONSTRAINT chat_setups_pkey PRIMARY KEY (install_id);

--
-- Name: chat_setups chat_setups_state_hash_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_setups
    ADD CONSTRAINT chat_setups_state_hash_key UNIQUE (state_hash);

--
-- Name: chat_thread_offers chat_thread_offers_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_thread_offers
    ADD CONSTRAINT chat_thread_offers_pkey PRIMARY KEY (id);

--
-- Name: chat_unfurl_targets chat_unfurl_targets_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_unfurl_targets
    ADD CONSTRAINT chat_unfurl_targets_pkey PRIMARY KEY (unfurl_id, kind, entity_id);

--
-- Name: chat_unfurls chat_unfurls_install_id_channel_id_message_ts_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_unfurls
    ADD CONSTRAINT chat_unfurls_install_id_channel_id_message_ts_key UNIQUE (install_id, channel_id, message_ts);

--
-- Name: chat_unfurls chat_unfurls_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_unfurls
    ADD CONSTRAINT chat_unfurls_pkey PRIMARY KEY (id);

--
-- Name: commands commands_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.commands
    ADD CONSTRAINT commands_pkey PRIMARY KEY (org_id, actor_id, operation_id);

--
-- Name: conversation_ask_cancellations conversation_ask_cancellations_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.conversation_ask_cancellations
    ADD CONSTRAINT conversation_ask_cancellations_pkey PRIMARY KEY (conversation_id, ask_operation);

--
-- Name: conversation_events conversation_events_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.conversation_events
    ADD CONSTRAINT conversation_events_pkey PRIMARY KEY (conversation_id, generation, harness_index);

--
-- Name: conversation_question_dismissals conversation_question_dismissals_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.conversation_question_dismissals
    ADD CONSTRAINT conversation_question_dismissals_pkey PRIMARY KEY (conversation_id, input_request_id);

--
-- Name: conversation_question_endings conversation_question_endings_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.conversation_question_endings
    ADD CONSTRAINT conversation_question_endings_pkey PRIMARY KEY (conversation_id, input_request_id);

--
-- Name: conversation_question_endings conversation_question_endings_reason_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.conversation_question_endings
    ADD CONSTRAINT conversation_question_endings_reason_check CHECK ((reason = ANY (ARRAY['change_raised'::text, 'change_merged'::text, 'thread_done'::text, 'thread_stopped'::text, 'source_gone'::text, 'ask_cancelled'::text]))) NOT VALID;

--
-- Name: conversation_sessions conversation_sessions_host_context_bounds; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.conversation_sessions
    ADD CONSTRAINT conversation_sessions_host_context_bounds CHECK ((((host_context_sha256 IS NULL) OR (host_context_sha256 ~ '^[0-9a-f]{64}$'::text)) AND ((host_context_delivery IS NULL) OR ((length(host_context_delivery) >= 1) AND (length(host_context_delivery) <= 512))))) NOT VALID;

--
-- Name: conversation_sessions conversation_sessions_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.conversation_sessions
    ADD CONSTRAINT conversation_sessions_pkey PRIMARY KEY (conversation_id, generation);

--
-- Name: delivery_sandbox_offer delivery_sandbox_offer_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.delivery_sandbox_offer
    ADD CONSTRAINT delivery_sandbox_offer_pkey PRIMARY KEY (id);

--
-- Name: dependency_preparation_runtimes dependency_preparation_runtimes_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.dependency_preparation_runtimes
    ADD CONSTRAINT dependency_preparation_runtimes_pkey PRIMARY KEY (singleton);

--
-- Name: desktop_authorizations desktop_authorizations_binding_hash_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.desktop_authorizations
    ADD CONSTRAINT desktop_authorizations_binding_hash_key UNIQUE (binding_hash);

--
-- Name: desktop_authorizations desktop_authorizations_code_hash_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.desktop_authorizations
    ADD CONSTRAINT desktop_authorizations_code_hash_key UNIQUE (code_hash);

--
-- Name: desktop_authorizations desktop_authorizations_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.desktop_authorizations
    ADD CONSTRAINT desktop_authorizations_pkey PRIMARY KEY (state);

--
-- Name: documents documents_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.documents
    ADD CONSTRAINT documents_pkey PRIMARY KEY (document_id);

--
-- Name: email_confirmations email_confirmations_connection_id_uid_validity_uid_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.email_confirmations
    ADD CONSTRAINT email_confirmations_connection_id_uid_validity_uid_key UNIQUE (connection_id, uid_validity, uid);

--
-- Name: email_confirmations email_confirmations_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.email_confirmations
    ADD CONSTRAINT email_confirmations_pkey PRIMARY KEY (id);

--
-- Name: external_decision_challenges external_decision_challenges_org_id_project_id_requester_ac_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.external_decision_challenges
    ADD CONSTRAINT external_decision_challenges_org_id_project_id_requester_ac_key UNIQUE (org_id, project_id, requester_actor_id, creation_operation_id);

--
-- Name: external_decision_challenges external_decision_challenges_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.external_decision_challenges
    ADD CONSTRAINT external_decision_challenges_pkey PRIMARY KEY (id);

--
-- Name: external_identities external_identities_issuer_subject_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.external_identities
    ADD CONSTRAINT external_identities_issuer_subject_key UNIQUE (issuer, subject);

--
-- Name: external_identities external_identities_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.external_identities
    ADD CONSTRAINT external_identities_pkey PRIMARY KEY (id);

--
-- Name: external_identities external_identities_user_id_issuer_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.external_identities
    ADD CONSTRAINT external_identities_user_id_issuer_key UNIQUE (user_id, issuer);

--
-- Name: federation_grants federation_grants_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.federation_grants
    ADD CONSTRAINT federation_grants_pkey PRIMARY KEY (identity_id, org_id);

--
-- Name: federation_handoffs federation_handoffs_code_hash_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.federation_handoffs
    ADD CONSTRAINT federation_handoffs_code_hash_key UNIQUE (code_hash);

--
-- Name: federation_handoffs federation_handoffs_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.federation_handoffs
    ADD CONSTRAINT federation_handoffs_pkey PRIMARY KEY (id);

--
-- Name: federation_identities federation_identities_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.federation_identities
    ADD CONSTRAINT federation_identities_pkey PRIMARY KEY (id);

--
-- Name: federation_identities federation_identities_provider_issuer_subject_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.federation_identities
    ADD CONSTRAINT federation_identities_provider_issuer_subject_key UNIQUE (provider, issuer, subject);

--
-- Name: federation_invitations federation_invitations_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.federation_invitations
    ADD CONSTRAINT federation_invitations_pkey PRIMARY KEY (provider, issuer, subject, org_id);

--
-- Name: federation_logins federation_logins_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.federation_logins
    ADD CONSTRAINT federation_logins_pkey PRIMARY KEY (state_hash);

--
-- Name: federation_tenant_sessions federation_tenant_sessions_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.federation_tenant_sessions
    ADD CONSTRAINT federation_tenant_sessions_pkey PRIMARY KEY (session_id);

--
-- Name: federation_tenants federation_tenants_origin_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.federation_tenants
    ADD CONSTRAINT federation_tenants_origin_key UNIQUE (origin);

--
-- Name: federation_tenants federation_tenants_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.federation_tenants
    ADD CONSTRAINT federation_tenants_pkey PRIMARY KEY (tenant_id);

--
-- Name: federation_tenants federation_tenants_token_hash_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.federation_tenants
    ADD CONSTRAINT federation_tenants_token_hash_key UNIQUE (token_hash);

--
-- Name: git_authorization_codes git_authorization_codes_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.git_authorization_codes
    ADD CONSTRAINT git_authorization_codes_pkey PRIMARY KEY (code_hash);

--
-- Name: git_connections git_connections_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.git_connections
    ADD CONSTRAINT git_connections_pkey PRIMARY KEY (id);

--
-- Name: git_connections git_connections_token_hash_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.git_connections
    ADD CONSTRAINT git_connections_token_hash_key UNIQUE (token_hash);

--
-- Name: git_device_codes git_device_codes_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.git_device_codes
    ADD CONSTRAINT git_device_codes_pkey PRIMARY KEY (device_code_hash);

--
-- Name: git_device_codes git_device_codes_user_code_hash_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.git_device_codes
    ADD CONSTRAINT git_device_codes_user_code_hash_key UNIQUE (user_code_hash);

--
-- Name: github_device_codes github_device_codes_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.github_device_codes
    ADD CONSTRAINT github_device_codes_pkey PRIMARY KEY (org_id, user_id);

--
-- Name: github_flows github_flows_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.github_flows
    ADD CONSTRAINT github_flows_pkey PRIMARY KEY (state_hash);

--
-- Name: github_flows github_flows_purpose_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.github_flows
    ADD CONSTRAINT github_flows_purpose_check CHECK ((purpose = ANY (ARRAY['link'::text, 'install'::text, 'app'::text]))) NOT VALID;

--
-- Name: github_installations github_installations_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.github_installations
    ADD CONSTRAINT github_installations_pkey PRIMARY KEY (org_id, installation_id);

--
-- Name: identity_administrators identity_administrators_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.identity_administrators
    ADD CONSTRAINT identity_administrators_pkey PRIMARY KEY (identity_id);

--
-- Name: identity_enrollment_flows identity_enrollment_flows_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.identity_enrollment_flows
    ADD CONSTRAINT identity_enrollment_flows_pkey PRIMARY KEY (id_hash);

--
-- Name: identity_invitations identity_invitations_org_id_issuer_subject_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.identity_invitations
    ADD CONSTRAINT identity_invitations_org_id_issuer_subject_key UNIQUE (org_id, issuer, subject);

--
-- Name: identity_invitations identity_invitations_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.identity_invitations
    ADD CONSTRAINT identity_invitations_pkey PRIMARY KEY (id);

--
-- Name: identity_join_requests identity_join_requests_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.identity_join_requests
    ADD CONSTRAINT identity_join_requests_pkey PRIMARY KEY (binding_hash);

--
-- Name: identity_login_flows identity_login_flows_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.identity_login_flows
    ADD CONSTRAINT identity_login_flows_pkey PRIMARY KEY (id_hash);

--
-- Name: identity_migration_plans identity_migration_plans_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.identity_migration_plans
    ADD CONSTRAINT identity_migration_plans_pkey PRIMARY KEY (id_hash);

--
-- Name: identity_providers identity_providers_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.identity_providers
    ADD CONSTRAINT identity_providers_pkey PRIMARY KEY (id);

--
-- Name: intelligence_channel_bindings intelligence_channel_bindings_org_id_connection_id_provider_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_channel_bindings
    ADD CONSTRAINT intelligence_channel_bindings_org_id_connection_id_provider_key UNIQUE (org_id, connection_id, provider, provider_workspace, external_member_id, resource_id);

--
-- Name: intelligence_channel_bindings intelligence_channel_bindings_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_channel_bindings
    ADD CONSTRAINT intelligence_channel_bindings_pkey PRIMARY KEY (id);

--
-- Name: intelligence_channel_bindings intelligence_channel_bindings_provider_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.intelligence_channel_bindings
    ADD CONSTRAINT intelligence_channel_bindings_provider_check CHECK ((provider = 'email'::text)) NOT VALID;

--
-- Name: intelligence_channel_cursors intelligence_channel_cursors_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_channel_cursors
    ADD CONSTRAINT intelligence_channel_cursors_pkey PRIMARY KEY (org_id, connection_id);

--
-- Name: intelligence_channel_threads intelligence_channel_threads_last_notice_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.intelligence_channel_threads
    ADD CONSTRAINT intelligence_channel_threads_last_notice_check CHECK ((char_length(last_notice) <= 128)) NOT VALID;

--
-- Name: intelligence_channel_threads intelligence_channel_threads_notice_card_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.intelligence_channel_threads
    ADD CONSTRAINT intelligence_channel_threads_notice_card_check CHECK ((pg_column_size(notice_card) <= 8192)) NOT VALID;

--
-- Name: intelligence_channel_threads intelligence_channel_threads_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_channel_threads
    ADD CONSTRAINT intelligence_channel_threads_pkey PRIMARY KEY (org_id, connection_id, provider_workspace, thread_key);

--
-- Name: intelligence_connection_requests intelligence_connection_reques_org_id_actor_id_operation_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_connection_requests
    ADD CONSTRAINT intelligence_connection_reques_org_id_actor_id_operation_id_key UNIQUE (org_id, actor_id, operation_id);

--
-- Name: intelligence_connection_requests intelligence_connection_requests_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_connection_requests
    ADD CONSTRAINT intelligence_connection_requests_pkey PRIMARY KEY (id);

--
-- Name: intelligence_connection_requests intelligence_connection_requests_provider_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.intelligence_connection_requests
    ADD CONSTRAINT intelligence_connection_requests_provider_check CHECK ((provider = ANY (ARRAY['claude'::text, 'openai'::text, 'grok'::text, 'other'::text, 'email'::text]))) NOT VALID;

--
-- Name: intelligence_context_sources intelligence_context_sources_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_context_sources
    ADD CONSTRAINT intelligence_context_sources_pkey PRIMARY KEY (conversation_id, source_id);

--
-- Name: intelligence_edges intelligence_edges_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_edges
    ADD CONSTRAINT intelligence_edges_pkey PRIMARY KEY (from_id, to_id, relation);

--
-- Name: intelligence_events intelligence_events_cursor_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_events
    ADD CONSTRAINT intelligence_events_cursor_key UNIQUE (cursor);

--
-- Name: intelligence_events intelligence_events_org_id_producer_operation_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_events
    ADD CONSTRAINT intelligence_events_org_id_producer_operation_id_key UNIQUE (org_id, producer, operation_id);

--
-- Name: intelligence_events intelligence_events_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_events
    ADD CONSTRAINT intelligence_events_pkey PRIMARY KEY (id);

--
-- Name: intelligence_external_native_sessions intelligence_external_native__external_grant_id_root_sessio_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_external_native_sessions
    ADD CONSTRAINT intelligence_external_native__external_grant_id_root_sessio_key UNIQUE (external_grant_id, root_session_id);

--
-- Name: intelligence_external_native_sessions intelligence_external_native_se_runtime_url_root_session_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_external_native_sessions
    ADD CONSTRAINT intelligence_external_native_se_runtime_url_root_session_id_key UNIQUE (runtime_url, root_session_id);

--
-- Name: intelligence_external_native_sessions intelligence_external_native_sessions_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_external_native_sessions
    ADD CONSTRAINT intelligence_external_native_sessions_pkey PRIMARY KEY (conversation_id);

--
-- Name: intelligence_goal_evidence intelligence_goal_evidence_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_goal_evidence
    ADD CONSTRAINT intelligence_goal_evidence_pkey PRIMARY KEY (id);

--
-- Name: intelligence_guidance_pins intelligence_guidance_pins_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_guidance_pins
    ADD CONSTRAINT intelligence_guidance_pins_pkey PRIMARY KEY (conversation_id, execution_id, skill_id, revision);

--
-- Name: intelligence_native_inputs intelligence_native_inputs_conversation_id_session_id_input_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_native_inputs
    ADD CONSTRAINT intelligence_native_inputs_conversation_id_session_id_input_key UNIQUE (conversation_id, session_id, input_request_id);

--
-- Name: intelligence_native_inputs intelligence_native_inputs_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_native_inputs
    ADD CONSTRAINT intelligence_native_inputs_pkey PRIMARY KEY (id);

--
-- Name: intelligence_organization_outbound_connections intelligence_organization_outbound_connections_org_id_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_organization_outbound_connections
    ADD CONSTRAINT intelligence_organization_outbound_connections_org_id_id_key UNIQUE (org_id, id);

--
-- Name: intelligence_organization_outbound_connections intelligence_organization_outbound_connections_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_organization_outbound_connections
    ADD CONSTRAINT intelligence_organization_outbound_connections_pkey PRIMARY KEY (id);

--
-- Name: intelligence_outbound_connections intelligence_outbound_connect_org_id_conversation_id_operat_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_outbound_connections
    ADD CONSTRAINT intelligence_outbound_connect_org_id_conversation_id_operat_key UNIQUE (org_id, conversation_id, operation_id);

--
-- Name: intelligence_outbound_connections intelligence_outbound_connections_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_outbound_connections
    ADD CONSTRAINT intelligence_outbound_connections_pkey PRIMARY KEY (id);

--
-- Name: intelligence_records intelligence_records_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_records
    ADD CONSTRAINT intelligence_records_pkey PRIMARY KEY (resource_id);

--
-- Name: intelligence_repository_sources intelligence_repository_sources_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_repository_sources
    ADD CONSTRAINT intelligence_repository_sources_pkey PRIMARY KEY (conversation_id, provider, repository_id);

--
-- Name: intelligence_skill_revisions intelligence_skill_revisions_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_skill_revisions
    ADD CONSTRAINT intelligence_skill_revisions_pkey PRIMARY KEY (skill_id, revision);

--
-- Name: intelligence_skills intelligence_skills_org_id_name_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_skills
    ADD CONSTRAINT intelligence_skills_org_id_name_key UNIQUE (org_id, name);

--
-- Name: intelligence_skills intelligence_skills_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_skills
    ADD CONSTRAINT intelligence_skills_pkey PRIMARY KEY (resource_id);

--
-- Name: intelligence_specialists intelligence_specialists_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_specialists
    ADD CONSTRAINT intelligence_specialists_pkey PRIMARY KEY (conversation_id, session_id);

--
-- Name: intelligence_specialists intelligence_specialists_specialist_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.intelligence_specialists
    ADD CONSTRAINT intelligence_specialists_specialist_check CHECK ((specialist = ANY (ARRAY['researcher'::text, 'product-author'::text, 'architect'::text, 'planner'::text, 'delivery-steward'::text, 'knowledge-curator'::text, 'signals-investigator'::text]))) NOT VALID;

--
-- Name: knowledge_draft_checkpoints knowledge_draft_checkpoints_conversation_id_operation_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.knowledge_draft_checkpoints
    ADD CONSTRAINT knowledge_draft_checkpoints_conversation_id_operation_id_key UNIQUE (conversation_id, operation_id);

--
-- Name: knowledge_draft_checkpoints knowledge_draft_checkpoints_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.knowledge_draft_checkpoints
    ADD CONSTRAINT knowledge_draft_checkpoints_pkey PRIMARY KEY (id);

--
-- Name: knowledge_file_acceptances knowledge_file_acceptances_action_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.knowledge_file_acceptances
    ADD CONSTRAINT knowledge_file_acceptances_action_check CHECK ((action = ANY (ARRAY['accept'::text, 'reject'::text, 'retire'::text]))) NOT VALID;

--
-- Name: knowledge_file_acceptances knowledge_file_acceptances_channel_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.knowledge_file_acceptances
    ADD CONSTRAINT knowledge_file_acceptances_channel_check CHECK (((channel IS NOT NULL) AND (channel = ANY (ARRAY['studio'::text, 'mcp-app'::text, 'system'::text])))) NOT VALID;

--
-- Name: knowledge_file_acceptances knowledge_file_acceptances_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.knowledge_file_acceptances
    ADD CONSTRAINT knowledge_file_acceptances_pkey PRIMARY KEY (id);

--
-- Name: knowledge_file_acceptances knowledge_file_acceptances_project_id_actor_id_operation_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.knowledge_file_acceptances
    ADD CONSTRAINT knowledge_file_acceptances_project_id_actor_id_operation_id_key UNIQUE (project_id, actor_id, operation_id);

--
-- Name: knowledge_file_heads knowledge_file_heads_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.knowledge_file_heads
    ADD CONSTRAINT knowledge_file_heads_pkey PRIMARY KEY (project_id);

--
-- Name: knowledge_file_proposals knowledge_file_proposals_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.knowledge_file_proposals
    ADD CONSTRAINT knowledge_file_proposals_pkey PRIMARY KEY (thread_id, file_id);

--
-- Name: knowledge_file_publications knowledge_file_publications_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.knowledge_file_publications
    ADD CONSTRAINT knowledge_file_publications_pkey PRIMARY KEY (project_id, revision);

--
-- Name: knowledge_file_publications knowledge_file_publications_project_id_actor_id_operation_i_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.knowledge_file_publications
    ADD CONSTRAINT knowledge_file_publications_project_id_actor_id_operation_i_key UNIQUE (project_id, actor_id, operation_id);

--
-- Name: knowledge_maintenance_projects knowledge_maintenance_projects_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.knowledge_maintenance_projects
    ADD CONSTRAINT knowledge_maintenance_projects_pkey PRIMARY KEY (project_id);

--
-- Name: knowledge_maintenance_reviews knowledge_maintenance_reviews_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.knowledge_maintenance_reviews
    ADD CONSTRAINT knowledge_maintenance_reviews_pkey PRIMARY KEY (id);

--
-- Name: knowledge_maintenance_reviews knowledge_maintenance_reviews_project_id_fingerprint_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.knowledge_maintenance_reviews
    ADD CONSTRAINT knowledge_maintenance_reviews_project_id_fingerprint_key UNIQUE (project_id, fingerprint);

--
-- Name: knowledge_maintenance_runs knowledge_maintenance_runs_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.knowledge_maintenance_runs
    ADD CONSTRAINT knowledge_maintenance_runs_pkey PRIMARY KEY (id);

--
-- Name: local_auth_attempts local_auth_attempts_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.local_auth_attempts
    ADD CONSTRAINT local_auth_attempts_pkey PRIMARY KEY (username_hash);

--
-- Name: local_auth_grants local_auth_grants_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.local_auth_grants
    ADD CONSTRAINT local_auth_grants_pkey PRIMARY KEY (user_id, org_id);

--
-- Name: local_credentials local_credentials_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.local_credentials
    ADD CONSTRAINT local_credentials_pkey PRIMARY KEY (user_id);

--
-- Name: local_credentials local_credentials_username_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.local_credentials
    ADD CONSTRAINT local_credentials_username_key UNIQUE (username);

--
-- Name: managed_tenant_activity_events managed_tenant_activity_events_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.managed_tenant_activity_events
    ADD CONSTRAINT managed_tenant_activity_events_pkey PRIMARY KEY (tenant_id, event_key);

--
-- Name: managed_tenant_activity managed_tenant_activity_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.managed_tenant_activity
    ADD CONSTRAINT managed_tenant_activity_pkey PRIMARY KEY (tenant_id);

--
-- Name: mcp_card_approvals mcp_card_approvals_action_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.mcp_card_approvals
    ADD CONSTRAINT mcp_card_approvals_action_check CHECK ((action = ANY (ARRAY['submit_change'::text, 'approve_change'::text, 'ask_for_changes'::text]))) NOT VALID;

--
-- Name: mcp_card_approvals mcp_card_approvals_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.mcp_card_approvals
    ADD CONSTRAINT mcp_card_approvals_pkey PRIMARY KEY (approval_hash);

--
-- Name: mcp_event_observations mcp_event_observations_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.mcp_event_observations
    ADD CONSTRAINT mcp_event_observations_pkey PRIMARY KEY (subscription_id, resource_id);

--
-- Name: mcp_event_subscriptions mcp_event_subscriptions_auth_header_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.mcp_event_subscriptions
    ADD CONSTRAINT mcp_event_subscriptions_auth_header_check CHECK ((char_length(auth_header) <= 4096)) NOT VALID;

--
-- Name: mcp_event_subscriptions mcp_event_subscriptions_event_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.mcp_event_subscriptions
    ADD CONSTRAINT mcp_event_subscriptions_event_check CHECK ((event = ANY (ARRAY['discovery.updated'::text, 'thread.updated'::text, 'decision.requested'::text, 'setup.updated'::text, 'message.updated'::text, 'thread.activity'::text]))) NOT VALID;

--
-- Name: mcp_event_subscriptions mcp_event_subscriptions_last_delivery_error_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.mcp_event_subscriptions
    ADD CONSTRAINT mcp_event_subscriptions_last_delivery_error_check CHECK ((char_length(last_delivery_error) <= 500)) NOT VALID;

--
-- Name: mcp_event_subscriptions mcp_event_subscriptions_origin_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.mcp_event_subscriptions
    ADD CONSTRAINT mcp_event_subscriptions_origin_check CHECK ((origin = ANY (ARRAY['client'::text, 'studio'::text, 'chat'::text, 'chat-thread-list'::text]))) NOT VALID;

--
-- Name: mcp_event_subscriptions mcp_event_subscriptions_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.mcp_event_subscriptions
    ADD CONSTRAINT mcp_event_subscriptions_pkey PRIMARY KEY (id);

--
-- Name: mcp_event_subscriptions mcp_event_subscriptions_previous_secret_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.mcp_event_subscriptions
    ADD CONSTRAINT mcp_event_subscriptions_previous_secret_check CHECK (((previous_secret ~ '^whsec_'::text) AND (char_length(previous_secret) <= 128))) NOT VALID;

--
-- Name: mcp_event_verifications mcp_event_verifications_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.mcp_event_verifications
    ADD CONSTRAINT mcp_event_verifications_pkey PRIMARY KEY (grant_id, url);

--
-- Name: mcp_feedback mcp_feedback_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.mcp_feedback
    ADD CONSTRAINT mcp_feedback_pkey PRIMARY KEY (id);

--
-- Name: media_attachments media_attachments_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.media_attachments
    ADD CONSTRAINT media_attachments_pkey PRIMARY KEY (id);

--
-- Name: media_attachments media_attachments_source_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.media_attachments
    ADD CONSTRAINT media_attachments_source_check CHECK ((source = ANY (ARRAY['upload'::text, 'walkthrough'::text, 'local'::text, 'composer'::text, 'chief'::text]))) NOT VALID;

--
-- Name: media_attachments media_attachments_target_kind_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.media_attachments
    ADD CONSTRAINT media_attachments_target_kind_check CHECK ((target_kind = ANY (ARRAY['thread'::text, 'change'::text, 'release'::text, 'conversation'::text]))) NOT VALID;

--
-- Name: media_links media_links_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.media_links
    ADD CONSTRAINT media_links_pkey PRIMARY KEY (id);

--
-- Name: media_links media_links_signature_sha256_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.media_links
    ADD CONSTRAINT media_links_signature_sha256_key UNIQUE (signature_sha256);

--
-- Name: media media_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.media
    ADD CONSTRAINT media_pkey PRIMARY KEY (id);

--
-- Name: member_coding_subscriptions member_coding_subscriptions_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.member_coding_subscriptions
    ADD CONSTRAINT member_coding_subscriptions_pkey PRIMARY KEY (user_id);

--
-- Name: member_connect_choices member_connect_choices_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.member_connect_choices
    ADD CONSTRAINT member_connect_choices_pkey PRIMARY KEY (org_id, member_id);

--
-- Name: member_github_accounts member_github_accounts_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.member_github_accounts
    ADD CONSTRAINT member_github_accounts_pkey PRIMARY KEY (user_id);

--
-- Name: member_notification_profiles member_notification_profiles_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.member_notification_profiles
    ADD CONSTRAINT member_notification_profiles_pkey PRIMARY KEY (org_id, member_id, target);

--
-- Name: member_update_choices member_update_choices_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.member_update_choices
    ADD CONSTRAINT member_update_choices_pkey PRIMARY KEY (org_id, member_id);

--
-- Name: memberships memberships_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.memberships
    ADD CONSTRAINT memberships_pkey PRIMARY KEY (org_id, user_id);

--
-- Name: memory_dream_owners memory_dream_owners_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.memory_dream_owners
    ADD CONSTRAINT memory_dream_owners_pkey PRIMARY KEY (org_id, owner_id);

--
-- Name: memory_dream_runs memory_dream_runs_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.memory_dream_runs
    ADD CONSTRAINT memory_dream_runs_pkey PRIMARY KEY (id);

--
-- Name: memory_evidence memory_evidence_org_id_owner_id_conversation_id_source_oper_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.memory_evidence
    ADD CONSTRAINT memory_evidence_org_id_owner_id_conversation_id_source_oper_key UNIQUE (org_id, owner_id, conversation_id, source_operation_id);

--
-- Name: memory_evidence memory_evidence_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.memory_evidence
    ADD CONSTRAINT memory_evidence_pkey PRIMARY KEY (id);

--
-- Name: memory_fact_index memory_fact_index_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.memory_fact_index
    ADD CONSTRAINT memory_fact_index_pkey PRIMARY KEY (org_id, owner_id, fact_id);

--
-- Name: memory_heads memory_heads_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.memory_heads
    ADD CONSTRAINT memory_heads_pkey PRIMARY KEY (org_id, owner_id);

--
-- Name: memory_lesson_offers memory_lesson_offers_org_id_owner_id_digest_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.memory_lesson_offers
    ADD CONSTRAINT memory_lesson_offers_org_id_owner_id_digest_key UNIQUE (org_id, owner_id, digest);

--
-- Name: memory_lesson_offers memory_lesson_offers_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.memory_lesson_offers
    ADD CONSTRAINT memory_lesson_offers_pkey PRIMARY KEY (id);

--
-- Name: memory_publications memory_publications_org_id_owner_id_operation_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.memory_publications
    ADD CONSTRAINT memory_publications_org_id_owner_id_operation_id_key UNIQUE (org_id, owner_id, operation_id);

--
-- Name: memory_publications memory_publications_org_id_owner_id_sequence_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.memory_publications
    ADD CONSTRAINT memory_publications_org_id_owner_id_sequence_key UNIQUE (org_id, owner_id, sequence);

--
-- Name: memory_publications memory_publications_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.memory_publications
    ADD CONSTRAINT memory_publications_pkey PRIMARY KEY (revision);

--
-- Name: memory_suppressions memory_suppressions_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.memory_suppressions
    ADD CONSTRAINT memory_suppressions_pkey PRIMARY KEY (id);

--
-- Name: model_aggregate_budgets model_aggregate_budgets_coding_max_calls_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.model_aggregate_budgets
    ADD CONSTRAINT model_aggregate_budgets_coding_max_calls_check CHECK (((coding_max_calls >= 1) AND (coding_max_calls <= 10000))) NOT VALID;

--
-- Name: model_aggregate_budgets model_aggregate_budgets_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.model_aggregate_budgets
    ADD CONSTRAINT model_aggregate_budgets_pkey PRIMARY KEY (id);

--
-- Name: model_aggregate_budgets model_aggregate_budgets_tenant_id_window_start_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.model_aggregate_budgets
    ADD CONSTRAINT model_aggregate_budgets_tenant_id_window_start_key UNIQUE (tenant_id, window_start);

--
-- Name: model_call_permits model_call_permits_class_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.model_call_permits
    ADD CONSTRAINT model_call_permits_class_check CHECK ((class = ANY (ARRAY['conversation'::text, 'coding'::text]))) NOT VALID;

--
-- Name: model_call_permits model_call_permits_connection_owner; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.model_call_permits
    ADD CONSTRAINT model_call_permits_connection_owner CHECK (((connection_id IS NOT NULL) <> (provider_connection_id IS NOT NULL))) NOT VALID;

--
-- Name: model_call_permits model_call_permits_interactive_budget; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.model_call_permits
    ADD CONSTRAINT model_call_permits_interactive_budget CHECK ((interactive_budget_id IS NOT NULL)) NOT VALID;

--
-- Name: model_call_permits model_call_permits_lease_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.model_call_permits
    ADD CONSTRAINT model_call_permits_lease_id_key UNIQUE (lease_id);

--
-- Name: model_call_permits model_call_permits_permit_hash_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.model_call_permits
    ADD CONSTRAINT model_call_permits_permit_hash_key UNIQUE (permit_hash);

--
-- Name: model_call_permits model_call_permits_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.model_call_permits
    ADD CONSTRAINT model_call_permits_pkey PRIMARY KEY (call_id);

--
-- Name: model_call_permits model_call_permits_provider_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.model_call_permits
    ADD CONSTRAINT model_call_permits_provider_check CHECK ((provider = ANY (ARRAY['openai.responses'::text, 'openai.chat'::text, 'anthropic.messages'::text, 'google.vertex.chat'::text, 'openrouter.chat'::text, 'tuara.chat'::text]))) NOT VALID;

--
-- Name: model_connections model_connection_active_state; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.model_connections
    ADD CONSTRAINT model_connection_active_state CHECK (((state <> 'active'::text) OR ((provider = 'google.vertex.chat'::text) AND (provider_binding IS NOT NULL) AND (jsonb_typeof(provider_binding) = 'object'::text)) OR COALESCE(((provider = ANY (ARRAY['openrouter.chat'::text, 'tuara.chat'::text])) AND (ownership = 'customer'::text) AND (provider_binding IS NOT NULL) AND ((provider_binding ->> 'kind'::text) = 'openshell'::text) AND ((provider_binding ->> 'providerName'::text) = (
CASE provider
    WHEN 'openrouter.chat'::text THEN 'openrouter-'::text
    ELSE 'tuara-'::text
END || replace((id)::text, '-'::text, ''::text)))), false) OR ((provider = ANY (ARRAY['openai.responses'::text, 'anthropic.messages'::text, 'google.vertex.chat'::text])) AND (enrollment_id IS NOT NULL) AND (google_subject IS NOT NULL) AND (exchange_verified_at IS NOT NULL) AND (inference_verified_at IS NOT NULL)))) NOT VALID;

--
-- Name: model_connections model_connections_org_id_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.model_connections
    ADD CONSTRAINT model_connections_org_id_id_key UNIQUE (org_id, id);

--
-- Name: model_connections model_connections_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.model_connections
    ADD CONSTRAINT model_connections_pkey PRIMARY KEY (id);

--
-- Name: model_connections model_connections_provider_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.model_connections
    ADD CONSTRAINT model_connections_provider_check CHECK ((provider = ANY (ARRAY['openai.responses'::text, 'anthropic.messages'::text, 'google.vertex.chat'::text, 'openrouter.chat'::text, 'tuara.chat'::text]))) NOT VALID;

--
-- Name: model_interactive_budgets model_interactive_budgets_class_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.model_interactive_budgets
    ADD CONSTRAINT model_interactive_budgets_class_check CHECK ((class = ANY (ARRAY['conversation'::text, 'coding'::text]))) NOT VALID;

--
-- Name: model_interactive_budgets model_interactive_budgets_max_calls_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.model_interactive_budgets
    ADD CONSTRAINT model_interactive_budgets_max_calls_check CHECK (((max_calls >= 1) AND (max_calls <= 1000))) NOT VALID;

--
-- Name: model_interactive_budgets model_interactive_budgets_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.model_interactive_budgets
    ADD CONSTRAINT model_interactive_budgets_pkey PRIMARY KEY (id);

--
-- Name: organizations organizations_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.organizations
    ADD CONSTRAINT organizations_pkey PRIMARY KEY (id);

--
-- Name: organizations organizations_slug_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.organizations
    ADD CONSTRAINT organizations_slug_key UNIQUE (slug);

--
-- Name: our_git_repositories our_git_repositories_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.our_git_repositories
    ADD CONSTRAINT our_git_repositories_pkey PRIMARY KEY (id);

--
-- Name: intelligence_outbound_connections outbound_organization_identity; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_outbound_connections
    ADD CONSTRAINT outbound_organization_identity UNIQUE (org_id, id);

--
-- Name: platform_telemetry_windows platform_telemetry_windows_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.platform_telemetry_windows
    ADD CONSTRAINT platform_telemetry_windows_pkey PRIMARY KEY (window_start);

--
-- Name: project_build_candidates project_build_candidates_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.project_build_candidates
    ADD CONSTRAINT project_build_candidates_pkey PRIMARY KEY (project_id, connection_id);

--
-- Name: project_build_candidates project_build_candidates_project_id_position_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.project_build_candidates
    ADD CONSTRAINT project_build_candidates_project_id_position_key UNIQUE (project_id, "position");

--
-- Name: project_build_connections project_build_connections_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.project_build_connections
    ADD CONSTRAINT project_build_connections_pkey PRIMARY KEY (project_id);

--
-- Name: project_dependency_preparations project_dependency_preparations_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.project_dependency_preparations
    ADD CONSTRAINT project_dependency_preparations_pkey PRIMARY KEY (project_id, repository_id, platform, workspace, ecosystem);

--
-- Name: project_repositories project_repositories_base_branch_length; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.project_repositories
    ADD CONSTRAINT project_repositories_base_branch_length CHECK (((base_branch IS NULL) OR ((length(base_branch) >= 1) AND (length(base_branch) <= 255)))) NOT VALID;

--
-- Name: project_repositories project_repositories_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.project_repositories
    ADD CONSTRAINT project_repositories_pkey PRIMARY KEY (project_id, repository_id);

--
-- Name: project_snapshot_trials project_snapshot_trials_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.project_snapshot_trials
    ADD CONSTRAINT project_snapshot_trials_pkey PRIMARY KEY (id);

--
-- Name: project_snapshots project_snapshots_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.project_snapshots
    ADD CONSTRAINT project_snapshots_pkey PRIMARY KEY (project_id, runtime);

--
-- Name: project_telemetry_scopes project_telemetry_scopes_backend_tenant_id_backend_project__key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.project_telemetry_scopes
    ADD CONSTRAINT project_telemetry_scopes_backend_tenant_id_backend_project__key UNIQUE (backend_tenant_id, backend_project_id);

--
-- Name: project_telemetry_scopes project_telemetry_scopes_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.project_telemetry_scopes
    ADD CONSTRAINT project_telemetry_scopes_pkey PRIMARY KEY (project_id);

--
-- Name: project_variables project_variables_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.project_variables
    ADD CONSTRAINT project_variables_pkey PRIMARY KEY (id);

--
-- Name: project_variables project_variables_project_id_environment_name_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.project_variables
    ADD CONSTRAINT project_variables_project_id_environment_name_key UNIQUE (project_id, environment, name);

--
-- Name: projects projects_delivery_sandbox_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.projects
    ADD CONSTRAINT projects_delivery_sandbox_check CHECK (((delivery_docker = ANY (ARRAY['automatic'::text, 'always'::text, 'off'::text])) AND (delivery_size = ANY (ARRAY['small'::text, 'standard'::text, 'large'::text, 'extra-large'::text])) AND (delivery_largest_size = ANY (ARRAY['small'::text, 'standard'::text, 'large'::text, 'extra-large'::text])) AND (array_position(ARRAY['small'::text, 'standard'::text, 'large'::text, 'extra-large'::text], delivery_size) <= array_position(ARRAY['small'::text, 'standard'::text, 'large'::text, 'extra-large'::text], delivery_largest_size)))) NOT VALID;

--
-- Name: projects projects_delivery_variable_environment_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.projects
    ADD CONSTRAINT projects_delivery_variable_environment_check CHECK (((length(delivery_variable_environment) <= 128) AND (delivery_variable_environment !~ '[^a-zA-Z0-9_.-]'::text) AND (delivery_variable_revision > 0))) NOT VALID;

--
-- Name: projects projects_org_id_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.projects
    ADD CONSTRAINT projects_org_id_id_key UNIQUE (org_id, id);

--
-- Name: projects projects_org_id_slug_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.projects
    ADD CONSTRAINT projects_org_id_slug_key UNIQUE (org_id, slug);

--
-- Name: projects projects_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.projects
    ADD CONSTRAINT projects_pkey PRIMARY KEY (id);

--
-- Name: provider_connections provider_connections_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.provider_connections
    ADD CONSTRAINT provider_connections_pkey PRIMARY KEY (id);

--
-- Name: provider_connections provider_connections_tenant_id_provider_name_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.provider_connections
    ADD CONSTRAINT provider_connections_tenant_id_provider_name_key UNIQUE (tenant_id, provider_name);

--
-- Name: provider_model_calls provider_model_calls_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.provider_model_calls
    ADD CONSTRAINT provider_model_calls_pkey PRIMARY KEY (id);

--
-- Name: provider_model_defaults provider_model_defaults_decisions_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.provider_model_defaults
    ADD CONSTRAINT provider_model_defaults_decisions_check CHECK (((role = 'decisions'::text) OR (connection_id IS NOT NULL))) NOT VALID;

--
-- Name: provider_model_defaults provider_model_defaults_decisions_instance_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.provider_model_defaults
    ADD CONSTRAINT provider_model_defaults_decisions_instance_check CHECK (((role <> 'decisions'::text) OR (scope = 'instance'::text))) NOT VALID;

--
-- Name: provider_model_defaults provider_model_defaults_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.provider_model_defaults
    ADD CONSTRAINT provider_model_defaults_pkey PRIMARY KEY (id);

--
-- Name: provider_model_defaults provider_model_defaults_role_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.provider_model_defaults
    ADD CONSTRAINT provider_model_defaults_role_check CHECK ((role = ANY (ARRAY['system'::text, 'discovery'::text, 'delivery'::text, 'decisions'::text]))) NOT VALID;

--
-- Name: provider_model_defaults provider_model_defaults_tenant_id_scope_owner_user_id_role_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.provider_model_defaults
    ADD CONSTRAINT provider_model_defaults_tenant_id_scope_owner_user_id_role_key UNIQUE NULLS NOT DISTINCT (tenant_id, scope, owner_user_id, role);

--
-- Name: provider_model_reasoning provider_model_reasoning_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.provider_model_reasoning
    ADD CONSTRAINT provider_model_reasoning_pkey PRIMARY KEY (id);

--
-- Name: provider_model_reasoning provider_model_reasoning_tenant_id_scope_owner_user_id_role_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.provider_model_reasoning
    ADD CONSTRAINT provider_model_reasoning_tenant_id_scope_owner_user_id_role_key UNIQUE NULLS NOT DISTINCT (tenant_id, scope, owner_user_id, role);

--
-- Name: release_holds release_holds_operation_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.release_holds
    ADD CONSTRAINT release_holds_operation_id_key UNIQUE (operation_id);

--
-- Name: release_holds release_holds_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.release_holds
    ADD CONSTRAINT release_holds_pkey PRIMARY KEY (id);

--
-- Name: resources resources_org_id_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resources
    ADD CONSTRAINT resources_org_id_id_key UNIQUE (org_id, id);

--
-- Name: resources resources_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resources
    ADD CONSTRAINT resources_pkey PRIMARY KEY (id);

--
-- Name: sandbox_access_bindings sandbox_access_bindings_org_id_resource_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.sandbox_access_bindings
    ADD CONSTRAINT sandbox_access_bindings_org_id_resource_id_key UNIQUE (org_id, resource_id);

--
-- Name: sandbox_access_bindings sandbox_access_bindings_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.sandbox_access_bindings
    ADD CONSTRAINT sandbox_access_bindings_pkey PRIMARY KEY (tenant_id, sandbox_ref);

--
-- Name: signals_discovery_cursors signals_discovery_cursors_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.signals_discovery_cursors
    ADD CONSTRAINT signals_discovery_cursors_pkey PRIMARY KEY (project_id);

--
-- Name: signals_discovery_jobs signals_discovery_jobs_no_start_reason_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.signals_discovery_jobs
    ADD CONSTRAINT signals_discovery_jobs_no_start_reason_check CHECK ((no_start_reason = ANY (ARRAY['capacity'::text, 'permission'::text, 'timed_out'::text, 'no_repository'::text]))) NOT VALID;

--
-- Name: signals_discovery_jobs signals_discovery_jobs_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.signals_discovery_jobs
    ADD CONSTRAINT signals_discovery_jobs_pkey PRIMARY KEY (id);

--
-- Name: signals_discovery_jobs signals_discovery_jobs_project_id_incident_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.signals_discovery_jobs
    ADD CONSTRAINT signals_discovery_jobs_project_id_incident_id_key UNIQUE (project_id, incident_id);

--
-- Name: signals_discovery_jobs signals_discovery_jobs_project_id_source_key_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.signals_discovery_jobs
    ADD CONSTRAINT signals_discovery_jobs_project_id_source_key_key UNIQUE (project_id, source_key);

--
-- Name: signals_discovery_settings signals_discovery_settings_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.signals_discovery_settings
    ADD CONSTRAINT signals_discovery_settings_pkey PRIMARY KEY (project_id);

--
-- Name: slack_alignment_cards slack_alignment_cards_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.slack_alignment_cards
    ADD CONSTRAINT slack_alignment_cards_pkey PRIMARY KEY (id);

--
-- Name: slack_alignment_project_channels slack_alignment_project_channels_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.slack_alignment_project_channels
    ADD CONSTRAINT slack_alignment_project_channels_pkey PRIMARY KEY (install_id, project_id);

--
-- Name: slack_thread_list_events slack_thread_list_events_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.slack_thread_list_events
    ADD CONSTRAINT slack_thread_list_events_pkey PRIMARY KEY (install_id, resource_id, event_key);

--
-- Name: slack_thread_list_media slack_thread_list_media_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.slack_thread_list_media
    ADD CONSTRAINT slack_thread_list_media_pkey PRIMARY KEY (id);

--
-- Name: slack_thread_list_project_channels slack_thread_list_project_channels_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.slack_thread_list_project_channels
    ADD CONSTRAINT slack_thread_list_project_channels_pkey PRIMARY KEY (install_id, project_id);

--
-- Name: slack_thread_list_rows slack_thread_list_rows_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.slack_thread_list_rows
    ADD CONSTRAINT slack_thread_list_rows_pkey PRIMARY KEY (install_id, resource_id);

--
-- Name: slack_thread_list_stop_notices slack_thread_list_stop_notices_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.slack_thread_list_stop_notices
    ADD CONSTRAINT slack_thread_list_stop_notices_pkey PRIMARY KEY (install_id, channel_id, reason, external_user_id);

--
-- Name: source_change_conflicts source_change_conflicts_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_change_conflicts
    ADD CONSTRAINT source_change_conflicts_pkey PRIMARY KEY (first_change, second_change);

--
-- Name: source_change_landings source_change_landings_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_change_landings
    ADD CONSTRAINT source_change_landings_pkey PRIMARY KEY (repository_id, head_sha);

--
-- Name: source_change_patches source_change_patches_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_change_patches
    ADD CONSTRAINT source_change_patches_pkey PRIMARY KEY (repository_id, head_sha, base_sha, format);

--
-- Name: source_commit_edges source_commit_edges_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_commit_edges
    ADD CONSTRAINT source_commit_edges_pkey PRIMARY KEY (repository_id, sha);

--
-- Name: source_export_pulls source_export_pulls_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_export_pulls
    ADD CONSTRAINT source_export_pulls_pkey PRIMARY KEY (repository_id, thread_id, source_branch);

--
-- Name: source_export_targets source_export_targets_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_export_targets
    ADD CONSTRAINT source_export_targets_pkey PRIMARY KEY (repository_id);

--
-- Name: source_merged_revisions source_merged_revisions_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_merged_revisions
    ADD CONSTRAINT source_merged_revisions_pkey PRIMARY KEY (id);

--
-- Name: source_merged_revisions source_merged_revisions_project_id_provider_repository_id_b_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_merged_revisions
    ADD CONSTRAINT source_merged_revisions_project_id_provider_repository_id_b_key UNIQUE (project_id, provider, repository_id, branch_ref, commit_sha);

--
-- Name: source_release_scopes source_release_scopes_backend_tenant_id_backend_project_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_release_scopes
    ADD CONSTRAINT source_release_scopes_backend_tenant_id_backend_project_id_key UNIQUE (backend_tenant_id, backend_project_id);

--
-- Name: source_release_scopes source_release_scopes_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_release_scopes
    ADD CONSTRAINT source_release_scopes_pkey PRIMARY KEY (project_id, provider, repository_id);

--
-- Name: source_repository_refs source_repository_refs_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_repository_refs
    ADD CONSTRAINT source_repository_refs_pkey PRIMARY KEY (full_name);

--
-- Name: source_review_operations source_review_operations_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_review_operations
    ADD CONSTRAINT source_review_operations_pkey PRIMARY KEY (id);

--
-- Name: source_submissions source_submissions_description_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.source_submissions
    ADD CONSTRAINT source_submissions_description_check CHECK (((description IS NULL) OR ((char_length(description) >= 1) AND (char_length(description) <= 1000)))) NOT VALID;

--
-- Name: source_submissions source_submissions_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_submissions
    ADD CONSTRAINT source_submissions_pkey PRIMARY KEY (id);

--
-- Name: source_submissions source_submissions_source_branch_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.source_submissions
    ADD CONSTRAINT source_submissions_source_branch_check CHECK (((source_branch IS NULL) OR (((length(source_branch) >= 1) AND (length(source_branch) <= 255)) AND (source_branch !~~ 'threads/%'::text)))) NOT VALID;

--
-- Name: source_submissions source_submissions_state_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.source_submissions
    ADD CONSTRAINT source_submissions_state_check CHECK ((state = ANY (ARRAY['pending'::text, 'approved'::text, 'merged'::text, 'held'::text, 'rejected'::text]))) NOT VALID;

--
-- Name: studio_failure_records studio_failure_records_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.studio_failure_records
    ADD CONSTRAINT studio_failure_records_pkey PRIMARY KEY (error_id);

--
-- Name: team_code_checkpoint_parts team_code_checkpoint_parts_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_code_checkpoint_parts
    ADD CONSTRAINT team_code_checkpoint_parts_pkey PRIMARY KEY (thread_id, digest, part);

--
-- Name: team_code_checkpoints team_code_checkpoints_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_code_checkpoints
    ADD CONSTRAINT team_code_checkpoints_pkey PRIMARY KEY (id);

--
-- Name: team_code_checkpoints team_code_checkpoints_thread_id_digest_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_code_checkpoints
    ADD CONSTRAINT team_code_checkpoints_thread_id_digest_key UNIQUE (thread_id, digest);

--
-- Name: team_coding_attempts team_coding_attempts_harness_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.team_coding_attempts
    ADD CONSTRAINT team_coding_attempts_harness_check CHECK ((harness = ANY (ARRAY['claude'::text, 'codex'::text, 'cursor'::text, 'native'::text]))) NOT VALID;

--
-- Name: team_coding_attempts team_coding_attempts_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_coding_attempts
    ADD CONSTRAINT team_coding_attempts_pkey PRIMARY KEY (thread_id, attempt_id);

--
-- Name: team_coding_operations team_coding_operations_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_coding_operations
    ADD CONSTRAINT team_coding_operations_pkey PRIMARY KEY (thread_id, operation_id);

--
-- Name: team_coding_turns team_coding_turns_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_coding_turns
    ADD CONSTRAINT team_coding_turns_pkey PRIMARY KEY (thread_id, attempt_id, turn, generation);

--
-- Name: team_delegations team_delegations_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_delegations
    ADD CONSTRAINT team_delegations_pkey PRIMARY KEY (conversation_id, operation_id);

--
-- Name: team_deliveries team_deliveries_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_deliveries
    ADD CONSTRAINT team_deliveries_pkey PRIMARY KEY (id);

--
-- Name: team_deliveries team_deliveries_question_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_deliveries
    ADD CONSTRAINT team_deliveries_question_id_key UNIQUE (question_id);

--
-- Name: team_deliveries team_deliveries_sequence_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_deliveries
    ADD CONSTRAINT team_deliveries_sequence_key UNIQUE (sequence);

--
-- Name: team_deliveries team_deliveries_thread_id_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_deliveries
    ADD CONSTRAINT team_deliveries_thread_id_id_key UNIQUE (thread_id, id);

--
-- Name: team_delivery_bindings team_delivery_bindings_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_delivery_bindings
    ADD CONSTRAINT team_delivery_bindings_pkey PRIMARY KEY (id);

--
-- Name: team_delivery_bindings team_delivery_bindings_thread_id_generation_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_delivery_bindings
    ADD CONSTRAINT team_delivery_bindings_thread_id_generation_key UNIQUE (thread_id, generation);

--
-- Name: team_delivery_environments team_delivery_environments_phase_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.team_delivery_environments
    ADD CONSTRAINT team_delivery_environments_phase_check CHECK ((phase = ANY (ARRAY['requested'::text, 'starting'::text, 'active'::text, 'suspend_requested'::text, 'quiesced'::text, 'suspending'::text, 'suspended'::text, 'lost'::text, 'retired'::text]))) NOT VALID;

--
-- Name: team_delivery_environments team_delivery_environments_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_delivery_environments
    ADD CONSTRAINT team_delivery_environments_pkey PRIMARY KEY (thread_id);

--
-- Name: team_delivery_recoveries team_delivery_recoveries_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_delivery_recoveries
    ADD CONSTRAINT team_delivery_recoveries_pkey PRIMARY KEY (thread_id, generation);

--
-- Name: team_delivery_retries team_delivery_retries_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_delivery_retries
    ADD CONSTRAINT team_delivery_retries_pkey PRIMARY KEY (thread_id, actor_id, operation_id);

--
-- Name: team_delivery_suspensions team_delivery_suspensions_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_delivery_suspensions
    ADD CONSTRAINT team_delivery_suspensions_pkey PRIMARY KEY (thread_id, generation);

--
-- Name: team_message_recipients team_message_recipients_acknowledged_connection_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.team_message_recipients
    ADD CONSTRAINT team_message_recipients_acknowledged_connection_check CHECK (((acknowledged_connection IS NULL) OR (state = 'acknowledged'::text))) NOT VALID;

--
-- Name: team_message_recipients team_message_recipients_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_message_recipients
    ADD CONSTRAINT team_message_recipients_pkey PRIMARY KEY (message_id, recipient_id);

--
-- Name: team_messages team_messages_body_once; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.team_messages
    ADD CONSTRAINT team_messages_body_once CHECK ((((body IS NULL) <> (body_sealed IS NULL)) AND ((body_sealed IS NULL) = (key_version IS NULL)))) NOT VALID;

--
-- Name: team_messages team_messages_digest_version_known; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.team_messages
    ADD CONSTRAINT team_messages_digest_version_known CHECK ((digest_version = ANY (ARRAY[(0)::bigint, (1)::bigint]))) NOT VALID;

--
-- Name: team_messages team_messages_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_messages
    ADD CONSTRAINT team_messages_pkey PRIMARY KEY (id);

--
-- Name: team_messages team_messages_project_id_sender_id_operation_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_messages
    ADD CONSTRAINT team_messages_project_id_sender_id_operation_id_key UNIQUE (project_id, sender_id, operation_id);

--
-- Name: team_questions team_questions_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_questions
    ADD CONSTRAINT team_questions_pkey PRIMARY KEY (id);

--
-- Name: team_questions team_questions_thread_id_operation_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_questions
    ADD CONSTRAINT team_questions_thread_id_operation_id_key UNIQUE (thread_id, operation_id);

--
-- Name: team_validation_runs team_validation_runs_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_validation_runs
    ADD CONSTRAINT team_validation_runs_pkey PRIMARY KEY (thread_id, operation_id);

--
-- Name: team_work team_work_coding_agent_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.team_work
    ADD CONSTRAINT team_work_coding_agent_check CHECK ((coding_agent = ANY (ARRAY['claude'::text, 'codex'::text, 'cursor'::text]))) NOT VALID;

--
-- Name: team_work team_work_conversation_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_work
    ADD CONSTRAINT team_work_conversation_id_key UNIQUE (conversation_id);

--
-- Name: team_work team_work_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_work
    ADD CONSTRAINT team_work_pkey PRIMARY KEY (thread_id);

--
-- Name: team_work team_work_state_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.team_work
    ADD CONSTRAINT team_work_state_check CHECK ((state = ANY (ARRAY['queued'::text, 'running'::text, 'waiting'::text, 'ready'::text, 'blocked'::text, 'failed'::text, 'completed'::text, 'stopped'::text]))) NOT VALID;

--
-- Name: team_workspace_bindings team_workspace_bindings_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_workspace_bindings
    ADD CONSTRAINT team_workspace_bindings_pkey PRIMARY KEY (id);

--
-- Name: team_workspace_bindings team_workspace_bindings_project_id_generation_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_workspace_bindings
    ADD CONSTRAINT team_workspace_bindings_project_id_generation_key UNIQUE (project_id, generation);

--
-- Name: team_workspaces team_workspaces_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_workspaces
    ADD CONSTRAINT team_workspaces_pkey PRIMARY KEY (project_id);

--
-- Name: telemetry_alert_deliveries telemetry_alert_deliveries_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.telemetry_alert_deliveries
    ADD CONSTRAINT telemetry_alert_deliveries_pkey PRIMARY KEY (id);

--
-- Name: telemetry_alerts telemetry_alerts_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.telemetry_alerts
    ADD CONSTRAINT telemetry_alerts_pkey PRIMARY KEY (id);

--
-- Name: thread_activity thread_activity_kind_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.thread_activity
    ADD CONSTRAINT thread_activity_kind_check CHECK ((kind = ANY (ARRAY['joined'::text, 'participant_added'::text, 'participant_removed'::text, 'message'::text, 'comment'::text, 'revision'::text, 'review_requested'::text, 'review_withdrawn'::text, 'shared'::text, 'proposal'::text, 'decision'::text, 'change'::text, 'outcome'::text, 'media'::text, 'picked_up'::text, 'nudge'::text, 'idle'::text, 'overlap'::text, 'hold'::text]))) NOT VALID;

--
-- Name: thread_activity thread_activity_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_activity
    ADD CONSTRAINT thread_activity_pkey PRIMARY KEY (id);

--
-- Name: thread_activity thread_activity_subject_kind_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.thread_activity
    ADD CONSTRAINT thread_activity_subject_kind_check CHECK ((subject_kind = ANY (ARRAY['document'::text, 'change'::text, 'message'::text, 'member'::text, 'entry'::text]))) NOT VALID;

--
-- Name: thread_branch_heads thread_branch_heads_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_branch_heads
    ADD CONSTRAINT thread_branch_heads_pkey PRIMARY KEY (thread_id, repository_id);

--
-- Name: thread_closeouts thread_closeouts_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_closeouts
    ADD CONSTRAINT thread_closeouts_pkey PRIMARY KEY (thread_id);

--
-- Name: thread_closures thread_closures_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_closures
    ADD CONSTRAINT thread_closures_pkey PRIMARY KEY (thread_id);

--
-- Name: thread_external_changes thread_external_changes_operation_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_external_changes
    ADD CONSTRAINT thread_external_changes_operation_id_key UNIQUE (operation_id);

--
-- Name: thread_external_changes thread_external_changes_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_external_changes
    ADD CONSTRAINT thread_external_changes_pkey PRIMARY KEY (id);

--
-- Name: thread_external_changes thread_external_changes_project_id_provider_external_reposi_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_external_changes
    ADD CONSTRAINT thread_external_changes_project_id_provider_external_reposi_key UNIQUE (project_id, provider, external_repository_id, external_change_id);

--
-- Name: thread_idle_notices thread_idle_notices_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_idle_notices
    ADD CONSTRAINT thread_idle_notices_pkey PRIMARY KEY (thread_id);

--
-- Name: thread_knowledge_fetches thread_knowledge_fetches_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_knowledge_fetches
    ADD CONSTRAINT thread_knowledge_fetches_pkey PRIMARY KEY (id);

--
-- Name: thread_lesson_triggers thread_lesson_triggers_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_lesson_triggers
    ADD CONSTRAINT thread_lesson_triggers_pkey PRIMARY KEY (thread_id, document_id, kind, via);

--
-- Name: thread_lesson_uses thread_lesson_uses_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_lesson_uses
    ADD CONSTRAINT thread_lesson_uses_pkey PRIMARY KEY (thread_id, document_id, kind, via);

--
-- Name: thread_nudges thread_nudges_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_nudges
    ADD CONSTRAINT thread_nudges_pkey PRIMARY KEY (id);

--
-- Name: thread_source_bindings thread_source_bindings_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_source_bindings
    ADD CONSTRAINT thread_source_bindings_pkey PRIMARY KEY (thread_id);

--
-- Name: thread_status_overrides thread_status_overrides_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_status_overrides
    ADD CONSTRAINT thread_status_overrides_pkey PRIMARY KEY (thread_id);

--
-- Name: thread_subscriptions thread_subscriptions_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_subscriptions
    ADD CONSTRAINT thread_subscriptions_pkey PRIMARY KEY (thread_id, member_id);

--
-- Name: users users_google_subject_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.users
    ADD CONSTRAINT users_google_subject_key UNIQUE (google_subject);

--
-- Name: users users_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.users
    ADD CONSTRAINT users_pkey PRIMARY KEY (id);

--
-- Name: users users_preferred_coding_agent_check; Type: CHECK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE public.users
    ADD CONSTRAINT users_preferred_coding_agent_check CHECK ((preferred_coding_agent = ANY (ARRAY['claude'::text, 'codex'::text, 'cursor'::text]))) NOT VALID;

--
-- Name: vocabulary_changes vocabulary_changes_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.vocabulary_changes
    ADD CONSTRAINT vocabulary_changes_pkey PRIMARY KEY (id);

--
-- Name: vocabulary_evidence vocabulary_evidence_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.vocabulary_evidence
    ADD CONSTRAINT vocabulary_evidence_pkey PRIMARY KEY (id);

--
-- Name: vocabulary_evidence vocabulary_evidence_project_id_reference_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.vocabulary_evidence
    ADD CONSTRAINT vocabulary_evidence_project_id_reference_key UNIQUE (project_id, reference);

--
-- Name: vocabulary_inventories vocabulary_inventories_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.vocabulary_inventories
    ADD CONSTRAINT vocabulary_inventories_pkey PRIMARY KEY (project_id, repo, commit_id);

--
-- Name: vocabulary_runs vocabulary_runs_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.vocabulary_runs
    ADD CONSTRAINT vocabulary_runs_pkey PRIMARY KEY (id);

--
-- Name: vocabulary_settings vocabulary_settings_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.vocabulary_settings
    ADD CONSTRAINT vocabulary_settings_pkey PRIMARY KEY (project_id);

--
-- Name: vocabulary_suppressions vocabulary_suppressions_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.vocabulary_suppressions
    ADD CONSTRAINT vocabulary_suppressions_pkey PRIMARY KEY (id);

--
-- Name: web_research_urls web_research_urls_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.web_research_urls
    ADD CONSTRAINT web_research_urls_pkey PRIMARY KEY (conversation_id, url_hash);

--
-- Name: web_research_usage web_research_usage_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.web_research_usage
    ADD CONSTRAINT web_research_usage_pkey PRIMARY KEY (conversation_id, ask_id);

--
-- Name: web_search_settings web_search_settings_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.web_search_settings
    ADD CONSTRAINT web_search_settings_pkey PRIMARY KEY (singleton);

--
-- Name: workspace_artifacts workspace_artifacts_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.workspace_artifacts
    ADD CONSTRAINT workspace_artifacts_pkey PRIMARY KEY (document_id);

--
-- Name: workspace_attachments workspace_attachments_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.workspace_attachments
    ADD CONSTRAINT workspace_attachments_pkey PRIMARY KEY (id);

--
-- Name: workspace_discussions workspace_discussions_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.workspace_discussions
    ADD CONSTRAINT workspace_discussions_pkey PRIMARY KEY (id);

--
-- Name: workspace_links workspace_links_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.workspace_links
    ADD CONSTRAINT workspace_links_pkey PRIMARY KEY (id);

--
-- Name: workspace_messages workspace_messages_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.workspace_messages
    ADD CONSTRAINT workspace_messages_pkey PRIMARY KEY (id);

--
-- Name: workspace_messages workspace_messages_thread_id_author_id_operation_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.workspace_messages
    ADD CONSTRAINT workspace_messages_thread_id_author_id_operation_id_key UNIQUE (thread_id, author_id, operation_id);

--
-- Name: workspace_pins workspace_pins_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.workspace_pins
    ADD CONSTRAINT workspace_pins_pkey PRIMARY KEY (user_id, resource_id);

--
-- Name: workspace_questions workspace_questions_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.workspace_questions
    ADD CONSTRAINT workspace_questions_pkey PRIMARY KEY (id);

--
-- Name: workspace_reviews workspace_reviews_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.workspace_reviews
    ADD CONSTRAINT workspace_reviews_pkey PRIMARY KEY (id);

--
-- Name: workspace_thread_members workspace_thread_members_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.workspace_thread_members
    ADD CONSTRAINT workspace_thread_members_pkey PRIMARY KEY (thread_id, user_id);

--
-- Name: workspace_threads workspace_threads_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.workspace_threads
    ADD CONSTRAINT workspace_threads_pkey PRIMARY KEY (id);

--
-- Name: agent_authorization_codes_expiry; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX agent_authorization_codes_expiry ON public.agent_authorization_codes USING btree (expires_at);

--
-- Name: agent_connections_actor; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX agent_connections_actor ON public.agent_connections USING btree (actor_id, created_at DESC);

--
-- Name: agent_conversations_thread; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX agent_conversations_thread ON public.agent_conversations USING btree (thread_id) WHERE ((thread_id IS NOT NULL) AND (NOT isolated));

--
-- Name: agent_conversations_title_backfill; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX agent_conversations_title_backfill ON public.agent_conversations USING btree (created_at DESC) WHERE ((title IS NULL) OR ((title = 'Conversation with Chief'::text) AND (title_source = 'message'::text)));

--
-- Name: agent_oauth_registrations_expiry; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX agent_oauth_registrations_expiry ON public.agent_oauth_registrations USING btree (expires_at);

--
-- Name: agent_token_bindings_expiry; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX agent_token_bindings_expiry ON public.agent_token_bindings USING btree (expires_at);

--
-- Name: alert_destinations_actor_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX alert_destinations_actor_idx ON public.alert_destinations USING btree (actor_id);

--
-- Name: app_secrets_key_id_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX app_secrets_key_id_idx ON public.app_secrets USING btree (key_id);

--
-- Name: audit_events_org_cursor; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX audit_events_org_cursor ON public.audit_events USING btree (org_id, id);

--
-- Name: audit_events_resource; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX audit_events_resource ON public.audit_events USING btree (resource_id, action, id);

--
-- Name: authz_grants_lookup; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX authz_grants_lookup ON public.authz_grants USING btree (org_id, subject_type, subject_id, resource_id);

--
-- Name: authz_grants_resource; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX authz_grants_resource ON public.authz_grants USING btree (org_id, resource_id);

--
-- Name: authz_grants_role_assignment; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX authz_grants_role_assignment ON public.authz_grants USING btree (org_id, resource_id, subject_type, subject_id) WHERE (source = 'role'::text);

--
-- Name: authz_group_members_user; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX authz_group_members_user ON public.authz_group_members USING btree (org_id, user_id, group_id);

--
-- Name: authz_lineage_issuer; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX authz_lineage_issuer ON public.authz_grant_lineage USING btree (org_id, issuer_id, authority_resource_id);

--
-- Name: authz_roles_org_tier; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX authz_roles_org_tier ON public.authz_roles USING btree (org_id, tier) WHERE (tier IS NOT NULL);

--
-- Name: backend_operations_browser_admission_pending; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX backend_operations_browser_admission_pending ON public.backend_operations USING btree (updated_at, operation_id) WHERE ((action = 'agent_message'::text) AND ((request ->> 'browserAdmission'::text) = 'true'::text) AND (state = ANY (ARRAY['pending'::text, 'dispatching'::text, 'unknown'::text])));

--
-- Name: backend_operations_org_resource_action; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX backend_operations_org_resource_action ON public.backend_operations USING btree (org_id, resource_id, action);

--
-- Name: browser_logins_created; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX browser_logins_created ON public.browser_logins USING btree (created_at);

--
-- Name: browser_sessions_expiry; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX browser_sessions_expiry ON public.browser_sessions USING btree (expires_at);

--
-- Name: browser_sessions_user; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX browser_sessions_user ON public.browser_sessions USING btree (user_id);

--
-- Name: chat_ambient_messages_open; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX chat_ambient_messages_open ON public.chat_ambient_messages USING btree (install_id, conversation_id, thread_id, received_at) WHERE (decided_at IS NULL);

--
-- Name: chat_asks_due; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX chat_asks_due ON public.chat_asks USING btree (next_check_at) WHERE (state = ANY (ARRAY['working'::text, 'waiting'::text]));

--
-- Name: chat_asks_open_invocation; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX chat_asks_open_invocation ON public.chat_asks USING btree (invocation_id) WHERE (state = ANY (ARRAY['working'::text, 'waiting'::text]));

--
-- Name: chat_decision_providers_org; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX chat_decision_providers_org ON public.chat_decision_providers USING btree (org_id) WHERE (project_id IS NULL);

--
-- Name: chat_decision_providers_project; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX chat_decision_providers_project ON public.chat_decision_providers USING btree (org_id, project_id) WHERE (project_id IS NOT NULL);

--
-- Name: chat_decisions_channel; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX chat_decisions_channel ON public.chat_decisions USING btree (install_id, conversation_id, created_at);

--
-- Name: chat_decisions_once; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX chat_decisions_once ON public.chat_decisions USING btree (install_id, last_event_id);

--
-- Name: chat_events_due; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX chat_events_due ON public.chat_events USING btree (received_at) WHERE (state = ANY (ARRAY['queued'::text, 'processing'::text]));

--
-- Name: chat_events_finished; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX chat_events_finished ON public.chat_events USING btree (updated_at) WHERE (state = ANY (ARRAY['done'::text, 'ignored'::text, 'failed'::text]));

--
-- Name: chat_installs_one_active; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX chat_installs_one_active ON public.chat_installs USING btree (org_id, provider) WHERE (revoked_at IS NULL);

--
-- Name: chat_link_offers_expiry; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX chat_link_offers_expiry ON public.chat_link_offers USING btree (expires_at);

--
-- Name: chat_link_offers_user; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX chat_link_offers_user ON public.chat_link_offers USING btree (install_id, external_user_id, created_at);

--
-- Name: chat_links_one_active; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX chat_links_one_active ON public.chat_links USING btree (install_id, external_user_id) WHERE (revoked_at IS NULL);

--
-- Name: chat_project_clarifications_user_lookup; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX chat_project_clarifications_user_lookup ON public.chat_project_clarifications USING btree (install_id, conversation_id, external_user_id, expires_at DESC);

--
-- Name: chat_prompts_message; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX chat_prompts_message ON public.chat_prompts USING btree (install_id, conversation_id, message_ts) WHERE (message_ts IS NOT NULL);

--
-- Name: chat_prompts_once; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX chat_prompts_once ON public.chat_prompts USING btree (install_id, external_user_id, kind, target_id, request_id);

--
-- Name: chat_prompts_unposted; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX chat_prompts_unposted ON public.chat_prompts USING btree (created_at) WHERE ((message_ts IS NULL) AND (state = 'open'::text));

--
-- Name: chat_setups_expiry; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX chat_setups_expiry ON public.chat_setups USING btree (expires_at);

--
-- Name: chat_setups_one; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX chat_setups_one ON public.chat_setups USING btree (org_id, provider);

--
-- Name: chat_thread_offers_decision; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX chat_thread_offers_decision ON public.chat_thread_offers USING btree (decision_id);

--
-- Name: chat_thread_offers_message; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX chat_thread_offers_message ON public.chat_thread_offers USING btree (install_id, conversation_id, message_ts) WHERE (message_ts IS NOT NULL);

--
-- Name: chat_thread_offers_one_per_thread; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX chat_thread_offers_one_per_thread ON public.chat_thread_offers USING btree (install_id, conversation_id, thread_id);

--
-- Name: chat_unfurl_targets_lookup_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX chat_unfurl_targets_lookup_idx ON public.chat_unfurl_targets USING btree (kind, entity_id);

--
-- Name: chat_unfurls_dirty_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX chat_unfurls_dirty_idx ON public.chat_unfurls USING btree (dirty_at) WHERE (dirty_at IS NOT NULL);

--
-- Name: chat_unfurls_expires_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX chat_unfurls_expires_idx ON public.chat_unfurls USING btree (expires_at);

--
-- Name: conversation_sessions_due; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX conversation_sessions_due ON public.conversation_sessions USING btree (last_activity_at) WHERE (state = 'active'::text);

--
-- Name: conversation_sessions_one_active; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX conversation_sessions_one_active ON public.conversation_sessions USING btree (conversation_id) WHERE (state = 'active'::text);

--
-- Name: desktop_authorizations_browser_session; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX desktop_authorizations_browser_session ON public.desktop_authorizations USING btree (browser_session_id) WHERE (browser_session_id IS NOT NULL);

--
-- Name: desktop_authorizations_expiry; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX desktop_authorizations_expiry ON public.desktop_authorizations USING btree (expires_at);

--
-- Name: email_confirmations_actor; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX email_confirmations_actor ON public.email_confirmations USING btree (actor_id, state, created_at);

--
-- Name: email_confirmations_connection; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX email_confirmations_connection ON public.email_confirmations USING btree (connection_id, state, created_at);

--
-- Name: external_decision_challenges_respondent; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX external_decision_challenges_respondent ON public.external_decision_challenges USING btree (org_id, respondent_id, state);

--
-- Name: federation_handoffs_expiry; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX federation_handoffs_expiry ON public.federation_handoffs USING btree (expires_at);

--
-- Name: git_authorization_codes_expiry; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX git_authorization_codes_expiry ON public.git_authorization_codes USING btree (expires_at);

--
-- Name: git_connections_actor; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX git_connections_actor ON public.git_connections USING btree (actor_id, created_at DESC);

--
-- Name: git_device_codes_expiry; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX git_device_codes_expiry ON public.git_device_codes USING btree (expires_at);

--
-- Name: intelligence_channel_threads_resource; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX intelligence_channel_threads_resource ON public.intelligence_channel_threads USING btree (resource_id);

--
-- Name: intelligence_edge_target; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX intelligence_edge_target ON public.intelligence_edges USING btree (to_id);

--
-- Name: intelligence_events_queue; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX intelligence_events_queue ON public.intelligence_events USING btree (org_id, direction, state, lease_until);

--
-- Name: intelligence_events_resource_cursor; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX intelligence_events_resource_cursor ON public.intelligence_events USING btree (org_id, resource_id, cursor);

--
-- Name: intelligence_hosted_feedback_admission; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX intelligence_hosted_feedback_admission ON public.intelligence_events USING btree (created_at) INCLUDE (thread_key) WHERE ((producer = 'studio:feedback.tools'::text) AND (kind = 'feedback.tool.reported'::text) AND (thread_key IS NOT NULL));

--
-- Name: intelligence_hosted_feedback_identity; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX intelligence_hosted_feedback_identity ON public.intelligence_events USING btree (operation_id) WHERE ((producer = 'studio:feedback.tools'::text) AND (kind = 'feedback.tool.reported'::text) AND (thread_key IS NOT NULL));

--
-- Name: intelligence_hosted_feedback_pending; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX intelligence_hosted_feedback_pending ON public.intelligence_events USING btree (thread_key, created_at, id) WHERE ((producer = 'studio:hosted-tool-feedback'::text) AND (kind = 'hosted-tool-feedback.send'::text) AND (direction = 'outbox'::text) AND (state = ANY (ARRAY['queued'::text, 'leased'::text])));

--
-- Name: intelligence_native_inputs_pending; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX intelligence_native_inputs_pending ON public.intelligence_native_inputs USING btree (org_id, conversation_id, state);

--
-- Name: intelligence_outbound_owner; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX intelligence_outbound_owner ON public.intelligence_outbound_connections USING btree (org_id, owner_id, created_at DESC);

--
-- Name: intelligence_provider_message_dedup; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX intelligence_provider_message_dedup ON public.intelligence_events USING btree (org_id, producer, connection_id, provider_message_id) WHERE (provider_message_id IS NOT NULL);

--
-- Name: intelligence_records_supersedes_active; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX intelligence_records_supersedes_active ON public.intelligence_records USING btree (supersedes_id) WHERE ((supersedes_id IS NOT NULL) AND (tombstoned_at IS NULL));

--
-- Name: intelligence_search; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX intelligence_search ON public.intelligence_records USING gin (search);

--
-- Name: knowledge_draft_latest; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX knowledge_draft_latest ON public.knowledge_draft_checkpoints USING btree (conversation_id, created_at DESC);

--
-- Name: knowledge_draft_tree_latest; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX knowledge_draft_tree_latest ON public.knowledge_draft_checkpoints USING btree (project_id, conversation_id, created_at DESC);

--
-- Name: knowledge_file_acceptances_file; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX knowledge_file_acceptances_file ON public.knowledge_file_acceptances USING btree (project_id, file_id, accepted_at);

--
-- Name: knowledge_file_acceptances_file_action_accepted; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX knowledge_file_acceptances_file_action_accepted ON public.knowledge_file_acceptances USING btree (file_id, action, accepted_at DESC);

--
-- Name: knowledge_file_publications_project_created; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX knowledge_file_publications_project_created ON public.knowledge_file_publications USING btree (project_id, created_at DESC);

--
-- Name: knowledge_maintenance_due; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX knowledge_maintenance_due ON public.knowledge_maintenance_projects USING btree (next_review) WHERE enabled;

--
-- Name: knowledge_maintenance_recent; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX knowledge_maintenance_recent ON public.knowledge_maintenance_reviews USING btree (project_id, created_at DESC);

--
-- Name: knowledge_maintenance_result; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX knowledge_maintenance_result ON public.knowledge_maintenance_reviews USING btree (project_id, result_revision) WHERE (result_revision IS NOT NULL);

--
-- Name: knowledge_maintenance_runs_one_active; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX knowledge_maintenance_runs_one_active ON public.knowledge_maintenance_runs USING btree (project_id) WHERE (state = ANY (ARRAY['queued'::text, 'running'::text]));

--
-- Name: knowledge_maintenance_runs_recent; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX knowledge_maintenance_runs_recent ON public.knowledge_maintenance_runs USING btree (project_id, started_at DESC);

--
-- Name: knowledge_maintenance_undone; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX knowledge_maintenance_undone ON public.knowledge_maintenance_reviews USING btree (project_id, undone_revision) WHERE (undone_revision IS NOT NULL);

--
-- Name: mcp_card_approvals_expires_at; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX mcp_card_approvals_expires_at ON public.mcp_card_approvals USING btree (expires_at);

--
-- Name: mcp_event_subscriptions_grant; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX mcp_event_subscriptions_grant ON public.mcp_event_subscriptions USING btree (grant_id);

--
-- Name: mcp_feedback_actor_recent; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX mcp_feedback_actor_recent ON public.mcp_feedback USING btree (actor_id, created_at);

--
-- Name: media_attachments_live; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX media_attachments_live ON public.media_attachments USING btree (media_id, target_kind, target_id) WHERE (removed_at IS NULL);

--
-- Name: media_attachments_target; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX media_attachments_target ON public.media_attachments USING btree (target_kind, target_id, attached_at, id) WHERE (removed_at IS NULL);

--
-- Name: media_expiry; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX media_expiry ON public.media USING btree (expires_at) WHERE ((expires_at IS NOT NULL) AND (state <> 'deleted'::text));

--
-- Name: media_links_expiry; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX media_links_expiry ON public.media_links USING btree (expires_at);

--
-- Name: media_poster; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX media_poster ON public.media USING btree (poster_id) WHERE (poster_id IS NOT NULL);

--
-- Name: media_unswept; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX media_unswept ON public.media USING btree (deleted_at) WHERE ((state = 'deleted'::text) AND (swept_at IS NULL));

--
-- Name: memory_dream_runs_one_active; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX memory_dream_runs_one_active ON public.memory_dream_runs USING btree (org_id, owner_id) WHERE (state = 'proposing'::text);

--
-- Name: memory_dream_runs_owner; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX memory_dream_runs_owner ON public.memory_dream_runs USING btree (org_id, owner_id, created_at);

--
-- Name: memory_evidence_pending; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX memory_evidence_pending ON public.memory_evidence USING btree (org_id, owner_id, captured_at) WHERE (state = 'pending'::text);

--
-- Name: memory_evidence_run; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX memory_evidence_run ON public.memory_evidence USING btree (run_id) WHERE (run_id IS NOT NULL);

--
-- Name: memory_suppressions_owner; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX memory_suppressions_owner ON public.memory_suppressions USING btree (org_id, owner_id) WHERE (restored_at IS NULL);

--
-- Name: model_call_permits_open_by_conversation; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX model_call_permits_open_by_conversation ON public.model_call_permits USING btree (conversation_id, deadline) WHERE (completion IS NULL);

--
-- Name: model_connection_default; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX model_connection_default ON public.model_connections USING btree (org_id, provider) WHERE is_default;

--
-- Name: model_customer_subject; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX model_customer_subject ON public.model_connections USING btree (org_id, google_subject, provider) WHERE ((ownership = 'customer'::text) AND (state = 'active'::text));

--
-- Name: model_interactive_budgets_window; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX model_interactive_budgets_window ON public.model_interactive_budgets USING btree (org_id, conversation_id, deadline);

--
-- Name: model_permit_interactive_budget; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX model_permit_interactive_budget ON public.model_call_permits USING btree (interactive_budget_id);

--
-- Name: organization_outbound_provider; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX organization_outbound_provider ON public.intelligence_organization_outbound_connections USING btree (org_id, provider_id, state);

--
-- Name: our_git_project_selection; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX our_git_project_selection ON public.our_git_repositories USING btree (project_id) WHERE selected;

--
-- Name: project_repositories_installation; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX project_repositories_installation ON public.project_repositories USING btree (org_id, installation_id);

--
-- Name: project_snapshot_trials_active; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX project_snapshot_trials_active ON public.project_snapshot_trials USING btree (project_id) WHERE (status = ANY (ARRAY['requested'::text, 'building'::text]));

--
-- Name: project_snapshot_trials_project; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX project_snapshot_trials_project ON public.project_snapshot_trials USING btree (project_id, requested_at);

--
-- Name: project_snapshots_requested; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX project_snapshots_requested ON public.project_snapshots USING btree (build_requested_at) WHERE (build_status = 'requested'::text);

--
-- Name: provider_instance_default; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX provider_instance_default ON public.provider_connections USING btree (tenant_id, slot) WHERE (selected AND (scope = 'instance'::text));

--
-- Name: provider_model_calls_aggregate; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX provider_model_calls_aggregate ON public.provider_model_calls USING btree (aggregate_budget_id);

--
-- Name: provider_model_calls_budget; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX provider_model_calls_budget ON public.provider_model_calls USING btree (budget_id);

--
-- Name: provider_organization_default; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX provider_organization_default ON public.provider_connections USING btree (tenant_id, org_id, slot) WHERE (selected AND (scope = 'organization'::text));

--
-- Name: provider_personal_default; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX provider_personal_default ON public.provider_connections USING btree (tenant_id, owner_user_id, slot) WHERE (selected AND (scope = 'personal'::text));

--
-- Name: release_holds_in_force; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX release_holds_in_force ON public.release_holds USING btree (backend_tenant_id, backend_project_id) WHERE (ended_at IS NULL);

--
-- Name: release_holds_thread; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX release_holds_thread ON public.release_holds USING btree (thread_id);

--
-- Name: resources_authorized_listing; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX resources_authorized_listing ON public.resources USING btree (org_id, kind, updated_at DESC, id);

--
-- Name: resources_parent; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX resources_parent ON public.resources USING btree (org_id, parent_id);

--
-- Name: resources_project_kind; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX resources_project_kind ON public.resources USING btree (org_id, project_id, kind, id);

--
-- Name: signals_discovery_jobs_due; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX signals_discovery_jobs_due ON public.signals_discovery_jobs USING btree (project_id, next_attempt_at, id) WHERE (state = ANY (ARRAY['pending'::text, 'thread_pending'::text]));

--
-- Name: signals_discovery_jobs_suggested_thread; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX signals_discovery_jobs_suggested_thread ON public.signals_discovery_jobs USING btree (thread_id) WHERE (kind <> 'incident'::text);

--
-- Name: signals_discovery_jobs_suggestions; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX signals_discovery_jobs_suggestions ON public.signals_discovery_jobs USING btree (project_id, created_at DESC, id) WHERE (kind <> 'incident'::text);

--
-- Name: signals_discovery_jobs_thread; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX signals_discovery_jobs_thread ON public.signals_discovery_jobs USING btree (thread_id) WHERE (thread_id IS NOT NULL);

--
-- Name: slack_alignment_cards_message_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX slack_alignment_cards_message_idx ON public.slack_alignment_cards USING btree (install_id, channel_id, message_ts) WHERE (message_ts IS NOT NULL);

--
-- Name: slack_alignment_cards_open_once; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX slack_alignment_cards_open_once ON public.slack_alignment_cards USING btree (install_id, document_id) WHERE (state = 'open'::text);

--
-- Name: slack_alignment_cards_unposted_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX slack_alignment_cards_unposted_idx ON public.slack_alignment_cards USING btree (created_at) WHERE ((message_ts IS NULL) AND (state = 'open'::text));

--
-- Name: slack_alignment_cards_unshown_outcome_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX slack_alignment_cards_unshown_outcome_idx ON public.slack_alignment_cards USING btree (updated_at) WHERE ((message_ts IS NOT NULL) AND (detail ? 'outcome'::text) AND (NOT (detail ? 'shown'::text)));

--
-- Name: slack_alignment_project_channels_install_channel_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX slack_alignment_project_channels_install_channel_idx ON public.slack_alignment_project_channels USING btree (install_id, channel_id) WHERE (channel_id IS NOT NULL);

--
-- Name: slack_thread_list_media_file_uniq; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX slack_thread_list_media_file_uniq ON public.slack_thread_list_media USING btree (install_id, resource_id, media_id, slack_file_id) WHERE (slack_file_id IS NOT NULL);

--
-- Name: slack_thread_list_media_lookup_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX slack_thread_list_media_lookup_idx ON public.slack_thread_list_media USING btree (media_id, resource_id);

--
-- Name: slack_thread_list_media_message_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX slack_thread_list_media_message_idx ON public.slack_thread_list_media USING btree (install_id, channel_id, message_ts) WHERE (message_ts IS NOT NULL);

--
-- Name: slack_thread_list_media_msg_uniq; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX slack_thread_list_media_msg_uniq ON public.slack_thread_list_media USING btree (install_id, resource_id, media_id, channel_id, message_ts) WHERE ((message_ts IS NOT NULL) AND (slack_file_id IS NULL));

--
-- Name: slack_thread_list_project_channels_install_channel_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX slack_thread_list_project_channels_install_channel_idx ON public.slack_thread_list_project_channels USING btree (install_id, channel_id) WHERE (channel_id IS NOT NULL);

--
-- Name: source_change_conflicts_second_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX source_change_conflicts_second_idx ON public.source_change_conflicts USING btree (second_change);

--
-- Name: source_change_landings_updated_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX source_change_landings_updated_idx ON public.source_change_landings USING btree (updated_at);

--
-- Name: source_change_patches_created_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX source_change_patches_created_idx ON public.source_change_patches USING btree (created_at);

--
-- Name: source_change_patches_format_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX source_change_patches_format_idx ON public.source_change_patches USING btree (format);

--
-- Name: source_merged_revision_history; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX source_merged_revision_history ON public.source_merged_revisions USING btree (project_id, observed_at DESC);

--
-- Name: source_submissions_head_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX source_submissions_head_idx ON public.source_submissions USING btree (repository_id, head_sha);

--
-- Name: source_submissions_open_branch_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX source_submissions_open_branch_idx ON public.source_submissions USING btree (thread_id, repository_id, source_branch) WHERE ((source_branch IS NOT NULL) AND (state = ANY (ARRAY['pending'::text, 'held'::text])));

--
-- Name: source_submissions_project_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX source_submissions_project_idx ON public.source_submissions USING btree (project_id, updated_at);

--
-- Name: source_submissions_thread_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX source_submissions_thread_idx ON public.source_submissions USING btree (thread_id, repository_id, created_at);

--
-- Name: studio_failure_records_created_at_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX studio_failure_records_created_at_idx ON public.studio_failure_records USING btree (created_at DESC);

--
-- Name: team_code_checkpoints_latest; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX team_code_checkpoints_latest ON public.team_code_checkpoints USING btree (thread_id, created_at DESC);

--
-- Name: team_coding_turns_started_at; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX team_coding_turns_started_at ON public.team_coding_turns USING btree (started_at);

--
-- Name: team_coding_turns_thread_generation; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX team_coding_turns_thread_generation ON public.team_coding_turns USING btree (thread_id, generation);

--
-- Name: team_deliveries_queued_due; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX team_deliveries_queued_due ON public.team_deliveries USING btree (next_attempt_at, sequence) WHERE (state = 'queued'::text);

--
-- Name: team_delivery_environments_suspend_requested; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX team_delivery_environments_suspend_requested ON public.team_delivery_environments USING btree (updated_at) WHERE (phase = 'suspend_requested'::text);

--
-- Name: team_delivery_one_active; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX team_delivery_one_active ON public.team_delivery_bindings USING btree (thread_id) WHERE (state = 'active'::text);

--
-- Name: team_delivery_operation; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX team_delivery_operation ON public.team_deliveries USING btree (thread_id, origin_actor_id, operation_id);

--
-- Name: team_delivery_order; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX team_delivery_order ON public.team_deliveries USING btree (thread_id, sequence) WHERE (state <> 'delivered'::text);

--
-- Name: team_delivery_unlinked_continuation; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX team_delivery_unlinked_continuation ON public.team_deliveries USING btree (thread_id) WHERE ((recovery_generation IS NULL) AND (origin_actor_id IS NULL) AND (operation_id ~~ 'replacement:%'::text));

--
-- Name: team_message_recipients_inbox; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX team_message_recipients_inbox ON public.team_message_recipients USING btree (recipient_id, message_id);

--
-- Name: team_message_recipients_recipient_state_message; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX team_message_recipients_recipient_state_message ON public.team_message_recipients USING btree (recipient_id, state, message_id);

--
-- Name: team_messages_org_created_id; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX team_messages_org_created_id ON public.team_messages USING btree (org_id, created_at DESC, id DESC);

--
-- Name: team_messages_reply_to; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX team_messages_reply_to ON public.team_messages USING btree (reply_to) WHERE (reply_to IS NOT NULL);

--
-- Name: team_messages_sender_recent; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX team_messages_sender_recent ON public.team_messages USING btree (project_id, sender_id, created_at);

--
-- Name: team_messages_thread; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX team_messages_thread ON public.team_messages USING btree (thread_id, created_at) WHERE (thread_id IS NOT NULL);

--
-- Name: team_questions_respondent_waiting; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX team_questions_respondent_waiting ON public.team_questions USING btree (respondent_id, thread_id) WHERE ((answer IS NULL) AND wait_for_answer);

--
-- Name: team_questions_unanswered_thread; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX team_questions_unanswered_thread ON public.team_questions USING btree (thread_id) WHERE (answer IS NULL);

--
-- Name: team_work_org_project_scope; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX team_work_org_project_scope ON public.team_work USING btree (org_id, project_id, (((scope_binding -> 'scope'::text) ->> 'id'::text))) WHERE (((scope_binding -> 'scope'::text) ->> 'id'::text) IS NOT NULL);

--
-- Name: team_work_project_updated; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX team_work_project_updated ON public.team_work USING btree (project_id, updated_at DESC);

--
-- Name: team_work_running_updated; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX team_work_running_updated ON public.team_work USING btree (updated_at) WHERE (state = 'running'::text);

--
-- Name: team_workspace_one_active; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX team_workspace_one_active ON public.team_workspace_bindings USING btree (project_id) WHERE (state = 'active'::text);

--
-- Name: telemetry_alert_deliveries_pending_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX telemetry_alert_deliveries_pending_idx ON public.telemetry_alert_deliveries USING btree (next_attempt_at) WHERE (state = 'pending'::text);

--
-- Name: telemetry_alerts_actor_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX telemetry_alerts_actor_idx ON public.telemetry_alerts USING btree (actor_id, created_at);

--
-- Name: thread_activity_one_pickup; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX thread_activity_one_pickup ON public.thread_activity USING btree (org_id, actor_id, subject_id, ((data ->> 'agent'::text))) WHERE (kind = 'picked_up'::text);

--
-- Name: thread_activity_operation; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX thread_activity_operation ON public.thread_activity USING btree (org_id, operation_id);

--
-- Name: thread_activity_recent; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX thread_activity_recent ON public.thread_activity USING btree (org_id, created_at);

--
-- Name: thread_activity_subject; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX thread_activity_subject ON public.thread_activity USING btree (subject_kind, subject_id, created_at) WHERE (subject_id IS NOT NULL);

--
-- Name: thread_activity_thread; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX thread_activity_thread ON public.thread_activity USING btree (thread_id, created_at) WHERE (thread_id IS NOT NULL);

--
-- Name: thread_branch_heads_ahead; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX thread_branch_heads_ahead ON public.thread_branch_heads USING btree (thread_id) WHERE ahead;

--
-- Name: thread_external_changes_external; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX thread_external_changes_external ON public.thread_external_changes USING btree (provider, external_repository_id, external_change_id);

--
-- Name: thread_external_changes_thread; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX thread_external_changes_thread ON public.thread_external_changes USING btree (thread_id);

--
-- Name: thread_knowledge_fetches_at; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX thread_knowledge_fetches_at ON public.thread_knowledge_fetches USING btree (at);

--
-- Name: thread_knowledge_fetches_thread_at; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX thread_knowledge_fetches_thread_at ON public.thread_knowledge_fetches USING btree (thread_id, at);

--
-- Name: thread_lesson_triggers_document; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX thread_lesson_triggers_document ON public.thread_lesson_triggers USING btree (project_id, document_id);

--
-- Name: thread_lesson_triggers_local; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX thread_lesson_triggers_local ON public.thread_lesson_triggers USING btree (actor_id, document_id, last_at) WHERE (actor_id IS NOT NULL);

--
-- Name: thread_lesson_uses_document; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX thread_lesson_uses_document ON public.thread_lesson_uses USING btree (project_id, document_id);

--
-- Name: thread_lesson_uses_local; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX thread_lesson_uses_local ON public.thread_lesson_uses USING btree (actor_id, document_id, last_at) WHERE (actor_id IS NOT NULL);

--
-- Name: thread_nudges_recent; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX thread_nudges_recent ON public.thread_nudges USING btree (thread_id, sender_id, recipient_id, created_at DESC);

--
-- Name: thread_source_bindings_project_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX thread_source_bindings_project_idx ON public.thread_source_bindings USING btree (project_id);

--
-- Name: thread_subscriptions_member; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX thread_subscriptions_member ON public.thread_subscriptions USING btree (member_id, thread_id) WHERE subscribed;

--
-- Name: vocabulary_changes_feed; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX vocabulary_changes_feed ON public.vocabulary_changes USING btree (project_id, created_at DESC);

--
-- Name: vocabulary_evidence_digest; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX vocabulary_evidence_digest ON public.vocabulary_evidence USING btree (project_id, digest);

--
-- Name: vocabulary_evidence_expires; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX vocabulary_evidence_expires ON public.vocabulary_evidence USING btree (expires_at) WHERE (state = ANY (ARRAY['pending'::text, 'held'::text]));

--
-- Name: vocabulary_evidence_pending; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX vocabulary_evidence_pending ON public.vocabulary_evidence USING btree (project_id, captured_at) WHERE (state = 'pending'::text);

--
-- Name: vocabulary_evidence_recent_shared; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX vocabulary_evidence_recent_shared ON public.vocabulary_evidence USING btree (project_id, captured_at DESC) WHERE ((NOT private) AND (excerpt IS NOT NULL));

--
-- Name: vocabulary_evidence_revoked; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX vocabulary_evidence_revoked ON public.vocabulary_evidence USING btree (project_id) WHERE (state = 'revoked'::text);

--
-- Name: vocabulary_evidence_run; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX vocabulary_evidence_run ON public.vocabulary_evidence USING btree (run_id) WHERE (run_id IS NOT NULL);

--
-- Name: vocabulary_inventories_latest; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX vocabulary_inventories_latest ON public.vocabulary_inventories USING btree (project_id, repo, scanned_at DESC);

--
-- Name: vocabulary_runs_one_active; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX vocabulary_runs_one_active ON public.vocabulary_runs USING btree (project_id) WHERE (state = 'proposing'::text);

--
-- Name: vocabulary_runs_project; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX vocabulary_runs_project ON public.vocabulary_runs USING btree (project_id, created_at DESC);

--
-- Name: vocabulary_settings_due; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX vocabulary_settings_due ON public.vocabulary_settings USING btree (next_due_at) WHERE (NOT paused);

--
-- Name: vocabulary_suppressions_project; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX vocabulary_suppressions_project ON public.vocabulary_suppressions USING btree (project_id, created_at);

--
-- Name: workspace_artifacts_thread; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX workspace_artifacts_thread ON public.workspace_artifacts USING btree (thread_id, created_at, document_id);

--
-- Name: workspace_attachments_thread; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX workspace_attachments_thread ON public.workspace_attachments USING btree (thread_id, created_at, id);

--
-- Name: workspace_discussions_thread; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX workspace_discussions_thread ON public.workspace_discussions USING btree (thread_id);

--
-- Name: workspace_links_thread; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX workspace_links_thread ON public.workspace_links USING btree (thread_id);

--
-- Name: workspace_messages_thread; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX workspace_messages_thread ON public.workspace_messages USING btree (thread_id, created_at, id);

--
-- Name: workspace_pins_user_thread; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX workspace_pins_user_thread ON public.workspace_pins USING btree (user_id, thread_id);

--
-- Name: workspace_reviews_document; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX workspace_reviews_document ON public.workspace_reviews USING btree (document_id, document_version, created_at);

--
-- Name: business_units business_units_security_parent_guard; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER business_units_security_parent_guard BEFORE INSERT OR UPDATE OF parent_id ON public.business_units FOR EACH ROW EXECUTE FUNCTION public.studio_security_parent_guard();

--
-- Name: intelligence_channel_bindings email_binding_epoch; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER email_binding_epoch BEFORE UPDATE ON public.intelligence_channel_bindings FOR EACH ROW EXECUTE FUNCTION public.email_binding_epoch();

--
-- Name: email_confirmations email_confirmation_immutable; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER email_confirmation_immutable BEFORE UPDATE ON public.email_confirmations FOR EACH ROW EXECUTE FUNCTION public.email_confirmation_immutable();

--
-- Name: external_decision_challenges external_decision_challenge_immutable; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER external_decision_challenge_immutable BEFORE INSERT OR UPDATE ON public.external_decision_challenges FOR EACH ROW EXECUTE FUNCTION public.external_decision_challenge_immutable();

--
-- Name: intelligence_native_inputs intelligence_native_input_immutable; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER intelligence_native_input_immutable BEFORE UPDATE ON public.intelligence_native_inputs FOR EACH ROW EXECUTE FUNCTION public.intelligence_native_input_immutable();

--
-- Name: intelligence_organization_outbound_connections intelligence_organization_outbound_immutable; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER intelligence_organization_outbound_immutable BEFORE UPDATE ON public.intelligence_organization_outbound_connections FOR EACH ROW EXECUTE FUNCTION public.intelligence_organization_outbound_immutable();

--
-- Name: intelligence_outbound_connections intelligence_outbound_immutable; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER intelligence_outbound_immutable BEFORE UPDATE ON public.intelligence_outbound_connections FOR EACH ROW EXECUTE FUNCTION public.intelligence_outbound_immutable();

--
-- Name: model_aggregate_budgets preserve_hosted_aggregate_budget; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER preserve_hosted_aggregate_budget BEFORE UPDATE ON public.model_aggregate_budgets FOR EACH ROW EXECUTE FUNCTION public.preserve_hosted_budget();

--
-- Name: model_interactive_budgets preserve_hosted_interactive_budget; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER preserve_hosted_interactive_budget BEFORE UPDATE ON public.model_interactive_budgets FOR EACH ROW EXECUTE FUNCTION public.preserve_hosted_budget();

--
-- Name: resources resources_security_parent_guard; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER resources_security_parent_guard BEFORE INSERT OR UPDATE OF parent_id ON public.resources FOR EACH ROW EXECUTE FUNCTION public.studio_security_parent_guard();

--
-- Name: agent_authorization_codes agent_authorization_codes_connection_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.agent_authorization_codes
    ADD CONSTRAINT agent_authorization_codes_connection_id_fkey FOREIGN KEY (connection_id) REFERENCES public.agent_connections(id) ON DELETE CASCADE;

--
-- Name: agent_connection_projects agent_connection_projects_connection_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.agent_connection_projects
    ADD CONSTRAINT agent_connection_projects_connection_id_fkey FOREIGN KEY (connection_id) REFERENCES public.agent_connections(id) ON DELETE CASCADE;

--
-- Name: agent_connection_projects agent_connection_projects_org_id_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.agent_connection_projects
    ADD CONSTRAINT agent_connection_projects_org_id_project_id_fkey FOREIGN KEY (org_id, project_id) REFERENCES public.projects(org_id, id);

--
-- Name: agent_connections agent_connections_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.agent_connections
    ADD CONSTRAINT agent_connections_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES public.users(id);

--
-- Name: agent_connections agent_connections_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.agent_connections
    ADD CONSTRAINT agent_connections_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: agent_connections agent_connections_org_id_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.agent_connections
    ADD CONSTRAINT agent_connections_org_id_project_id_fkey FOREIGN KEY (org_id, project_id) REFERENCES public.projects(org_id, id);

--
-- Name: agent_conversation_outputs agent_conversation_outputs_conversation_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.agent_conversation_outputs
    ADD CONSTRAINT agent_conversation_outputs_conversation_id_fkey FOREIGN KEY (conversation_id) REFERENCES public.agent_conversations(id);

--
-- Name: agent_conversations agent_conversations_creator_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.agent_conversations
    ADD CONSTRAINT agent_conversations_creator_id_fkey FOREIGN KEY (creator_id) REFERENCES public.users(id);

--
-- Name: agent_conversations agent_conversations_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.agent_conversations
    ADD CONSTRAINT agent_conversations_id_fkey FOREIGN KEY (id) REFERENCES public.resources(id) ON DELETE CASCADE;

--
-- Name: agent_conversations agent_conversations_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.agent_conversations
    ADD CONSTRAINT agent_conversations_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: agent_conversations agent_conversations_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.agent_conversations
    ADD CONSTRAINT agent_conversations_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id);

--
-- Name: agent_conversations agent_conversations_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.agent_conversations
    ADD CONSTRAINT agent_conversations_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.resources(id);

--
-- Name: agent_principals agent_principals_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.agent_principals
    ADD CONSTRAINT agent_principals_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: agent_principals agent_principals_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.agent_principals
    ADD CONSTRAINT agent_principals_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id);

--
-- Name: agent_principals agent_principals_resource_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.agent_principals
    ADD CONSTRAINT agent_principals_resource_id_fkey FOREIGN KEY (resource_id) REFERENCES public.resources(id);

--
-- Name: agent_token_bindings agent_token_bindings_agent_principal_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.agent_token_bindings
    ADD CONSTRAINT agent_token_bindings_agent_principal_id_fkey FOREIGN KEY (agent_principal_id) REFERENCES public.agent_principals(id);

--
-- Name: alert_destinations alert_destinations_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.alert_destinations
    ADD CONSTRAINT alert_destinations_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES public.users(id);

--
-- Name: audit_events audit_events_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.audit_events
    ADD CONSTRAINT audit_events_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES public.users(id);

--
-- Name: audit_events audit_events_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.audit_events
    ADD CONSTRAINT audit_events_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: authz_grant_lineage authz_grant_lineage_grant_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.authz_grant_lineage
    ADD CONSTRAINT authz_grant_lineage_grant_id_fkey FOREIGN KEY (grant_id) REFERENCES public.authz_grants(id) ON DELETE CASCADE;

--
-- Name: authz_grant_lineage authz_grant_lineage_issuer_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.authz_grant_lineage
    ADD CONSTRAINT authz_grant_lineage_issuer_id_fkey FOREIGN KEY (issuer_id) REFERENCES public.users(id);

--
-- Name: authz_grant_lineage authz_grant_lineage_org_id_authority_resource_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.authz_grant_lineage
    ADD CONSTRAINT authz_grant_lineage_org_id_authority_resource_id_fkey FOREIGN KEY (org_id, authority_resource_id) REFERENCES public.resources(org_id, id);

--
-- Name: authz_grant_lineage authz_grant_lineage_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.authz_grant_lineage
    ADD CONSTRAINT authz_grant_lineage_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: authz_grants authz_grants_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.authz_grants
    ADD CONSTRAINT authz_grants_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: authz_grants authz_grants_org_id_resource_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.authz_grants
    ADD CONSTRAINT authz_grants_org_id_resource_id_fkey FOREIGN KEY (org_id, resource_id) REFERENCES public.resources(org_id, id) ON DELETE CASCADE;

--
-- Name: authz_grants authz_grants_org_id_role_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.authz_grants
    ADD CONSTRAINT authz_grants_org_id_role_id_fkey FOREIGN KEY (org_id, role_id) REFERENCES public.authz_roles(org_id, id);

--
-- Name: authz_group_members authz_group_members_org_id_group_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.authz_group_members
    ADD CONSTRAINT authz_group_members_org_id_group_id_fkey FOREIGN KEY (org_id, group_id) REFERENCES public.authz_groups(org_id, id) ON DELETE CASCADE;

--
-- Name: authz_group_members authz_group_members_org_id_user_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.authz_group_members
    ADD CONSTRAINT authz_group_members_org_id_user_id_fkey FOREIGN KEY (org_id, user_id) REFERENCES public.memberships(org_id, user_id);

--
-- Name: authz_groups authz_groups_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.authz_groups
    ADD CONSTRAINT authz_groups_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: authz_invalidation_outbox authz_invalidation_outbox_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.authz_invalidation_outbox
    ADD CONSTRAINT authz_invalidation_outbox_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: authz_roles authz_roles_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.authz_roles
    ADD CONSTRAINT authz_roles_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: backend_acceptances backend_acceptances_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.backend_acceptances
    ADD CONSTRAINT backend_acceptances_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES public.users(id);

--
-- Name: backend_acceptances backend_acceptances_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.backend_acceptances
    ADD CONSTRAINT backend_acceptances_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.resources(id);

--
-- Name: backend_operations backend_operations_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.backend_operations
    ADD CONSTRAINT backend_operations_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES public.users(id);

--
-- Name: backend_operations backend_operations_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.backend_operations
    ADD CONSTRAINT backend_operations_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: backend_operations backend_operations_resource_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.backend_operations
    ADD CONSTRAINT backend_operations_resource_id_fkey FOREIGN KEY (resource_id) REFERENCES public.resources(id);

--
-- Name: backend_runs backend_runs_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.backend_runs
    ADD CONSTRAINT backend_runs_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: backend_runs backend_runs_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.backend_runs
    ADD CONSTRAINT backend_runs_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id);

--
-- Name: backend_runs backend_runs_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.backend_runs
    ADD CONSTRAINT backend_runs_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.resources(id);

--
-- Name: backend_submissions backend_submissions_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.backend_submissions
    ADD CONSTRAINT backend_submissions_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES public.users(id);

--
-- Name: backend_submissions backend_submissions_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.backend_submissions
    ADD CONSTRAINT backend_submissions_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.resources(id);

--
-- Name: browser_bootstraps browser_bootstraps_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.browser_bootstraps
    ADD CONSTRAINT browser_bootstraps_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: browser_bootstraps browser_bootstraps_user_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.browser_bootstraps
    ADD CONSTRAINT browser_bootstraps_user_id_fkey FOREIGN KEY (user_id) REFERENCES public.users(id);

--
-- Name: browser_invitations browser_invitations_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.browser_invitations
    ADD CONSTRAINT browser_invitations_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: browser_sessions browser_sessions_federation_identity_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.browser_sessions
    ADD CONSTRAINT browser_sessions_federation_identity_fkey FOREIGN KEY (federation_identity) REFERENCES public.federation_identities(id);

--
-- Name: browser_sessions browser_sessions_identity_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.browser_sessions
    ADD CONSTRAINT browser_sessions_identity_id_fkey FOREIGN KEY (identity_id) REFERENCES public.external_identities(id);

--
-- Name: browser_sessions browser_sessions_user_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.browser_sessions
    ADD CONSTRAINT browser_sessions_user_id_fkey FOREIGN KEY (user_id) REFERENCES public.users(id);

--
-- Name: build_connection_projects build_connection_projects_connection_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.build_connection_projects
    ADD CONSTRAINT build_connection_projects_connection_id_fkey FOREIGN KEY (connection_id) REFERENCES public.provider_connections(id);

--
-- Name: build_connection_projects build_connection_projects_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.build_connection_projects
    ADD CONSTRAINT build_connection_projects_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id);

--
-- Name: business_units business_units_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.business_units
    ADD CONSTRAINT business_units_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: business_units business_units_org_id_parent_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.business_units
    ADD CONSTRAINT business_units_org_id_parent_id_fkey FOREIGN KEY (org_id, parent_id) REFERENCES public.business_units(org_id, id);

--
-- Name: chat_ambient_messages chat_ambient_messages_install_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_ambient_messages
    ADD CONSTRAINT chat_ambient_messages_install_id_fkey FOREIGN KEY (install_id) REFERENCES public.chat_installs(id) ON DELETE CASCADE;

--
-- Name: chat_ambient_settings chat_ambient_settings_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_ambient_settings
    ADD CONSTRAINT chat_ambient_settings_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id) ON DELETE CASCADE;

--
-- Name: chat_ask_audiences chat_ask_audiences_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_ask_audiences
    ADD CONSTRAINT chat_ask_audiences_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES public.users(id) ON DELETE CASCADE;

--
-- Name: chat_ask_audiences chat_ask_audiences_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_ask_audiences
    ADD CONSTRAINT chat_ask_audiences_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id) ON DELETE CASCADE;

--
-- Name: chat_ask_participants chat_ask_participants_install_id_conversation_id_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_ask_participants
    ADD CONSTRAINT chat_ask_participants_install_id_conversation_id_thread_id_fkey FOREIGN KEY (install_id, conversation_id, thread_id) REFERENCES public.chat_asks(install_id, conversation_id, thread_id) ON UPDATE CASCADE ON DELETE CASCADE;

--
-- Name: chat_ask_participants chat_ask_participants_member_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_ask_participants
    ADD CONSTRAINT chat_ask_participants_member_id_fkey FOREIGN KEY (member_id) REFERENCES public.users(id) ON DELETE CASCADE;

--
-- Name: chat_asks chat_asks_install_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_asks
    ADD CONSTRAINT chat_asks_install_id_fkey FOREIGN KEY (install_id) REFERENCES public.chat_installs(id) ON DELETE CASCADE;

--
-- Name: chat_asks chat_asks_link_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_asks
    ADD CONSTRAINT chat_asks_link_id_fkey FOREIGN KEY (link_id) REFERENCES public.chat_links(id) ON DELETE CASCADE;

--
-- Name: chat_channel_notices chat_channel_notices_install_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_channel_notices
    ADD CONSTRAINT chat_channel_notices_install_id_fkey FOREIGN KEY (install_id) REFERENCES public.chat_installs(id) ON DELETE CASCADE;

--
-- Name: chat_channels chat_channels_install_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_channels
    ADD CONSTRAINT chat_channels_install_id_fkey FOREIGN KEY (install_id) REFERENCES public.chat_installs(id) ON DELETE CASCADE;

--
-- Name: chat_decision_labels chat_decision_labels_decision_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_decision_labels
    ADD CONSTRAINT chat_decision_labels_decision_id_fkey FOREIGN KEY (decision_id) REFERENCES public.chat_decisions(id) ON DELETE CASCADE;

--
-- Name: chat_decision_labels chat_decision_labels_labelled_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_decision_labels
    ADD CONSTRAINT chat_decision_labels_labelled_by_fkey FOREIGN KEY (labelled_by) REFERENCES public.users(id) ON DELETE SET NULL;

--
-- Name: chat_decision_providers chat_decision_providers_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_decision_providers
    ADD CONSTRAINT chat_decision_providers_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id) ON DELETE CASCADE;

--
-- Name: chat_decision_providers chat_decision_providers_org_id_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_decision_providers
    ADD CONSTRAINT chat_decision_providers_org_id_project_id_fkey FOREIGN KEY (org_id, project_id) REFERENCES public.projects(org_id, id) ON DELETE CASCADE;

--
-- Name: chat_decisions chat_decisions_install_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_decisions
    ADD CONSTRAINT chat_decisions_install_id_fkey FOREIGN KEY (install_id) REFERENCES public.chat_installs(id) ON DELETE CASCADE;

--
-- Name: chat_events chat_events_install_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_events
    ADD CONSTRAINT chat_events_install_id_fkey FOREIGN KEY (install_id) REFERENCES public.chat_installs(id) ON DELETE CASCADE;

--
-- Name: chat_installs chat_installs_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_installs
    ADD CONSTRAINT chat_installs_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id) ON DELETE CASCADE;

--
-- Name: chat_installs chat_installs_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_installs
    ADD CONSTRAINT chat_installs_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id) ON DELETE SET NULL;

--
-- Name: chat_installs chat_installs_thread_list_connection_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_installs
    ADD CONSTRAINT chat_installs_thread_list_connection_fkey FOREIGN KEY (thread_list_connection) REFERENCES public.agent_connections(id) ON DELETE SET NULL;

--
-- Name: chat_intros chat_intros_install_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_intros
    ADD CONSTRAINT chat_intros_install_id_fkey FOREIGN KEY (install_id) REFERENCES public.chat_installs(id) ON DELETE CASCADE;

--
-- Name: chat_link_offers chat_link_offers_install_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_link_offers
    ADD CONSTRAINT chat_link_offers_install_id_fkey FOREIGN KEY (install_id) REFERENCES public.chat_installs(id) ON DELETE CASCADE;

--
-- Name: chat_links chat_links_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_links
    ADD CONSTRAINT chat_links_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES public.users(id) ON DELETE CASCADE;

--
-- Name: chat_links chat_links_connection_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_links
    ADD CONSTRAINT chat_links_connection_id_fkey FOREIGN KEY (connection_id) REFERENCES public.agent_connections(id) ON DELETE CASCADE;

--
-- Name: chat_links chat_links_install_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_links
    ADD CONSTRAINT chat_links_install_id_fkey FOREIGN KEY (install_id) REFERENCES public.chat_installs(id) ON DELETE CASCADE;

--
-- Name: chat_mute_notes chat_mute_notes_install_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_mute_notes
    ADD CONSTRAINT chat_mute_notes_install_id_fkey FOREIGN KEY (install_id) REFERENCES public.chat_installs(id) ON DELETE CASCADE;

--
-- Name: chat_mutes chat_mutes_install_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_mutes
    ADD CONSTRAINT chat_mutes_install_id_fkey FOREIGN KEY (install_id) REFERENCES public.chat_installs(id) ON DELETE CASCADE;

--
-- Name: chat_project_clarifications chat_project_clarifications_install_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_project_clarifications
    ADD CONSTRAINT chat_project_clarifications_install_id_fkey FOREIGN KEY (install_id) REFERENCES public.chat_installs(id) ON DELETE CASCADE;

--
-- Name: chat_prompts chat_prompts_install_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_prompts
    ADD CONSTRAINT chat_prompts_install_id_fkey FOREIGN KEY (install_id) REFERENCES public.chat_installs(id) ON DELETE CASCADE;

--
-- Name: chat_quiet chat_quiet_install_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_quiet
    ADD CONSTRAINT chat_quiet_install_id_fkey FOREIGN KEY (install_id) REFERENCES public.chat_installs(id) ON DELETE CASCADE;

--
-- Name: chat_setups chat_setups_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_setups
    ADD CONSTRAINT chat_setups_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id) ON DELETE CASCADE;

--
-- Name: chat_setups chat_setups_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_setups
    ADD CONSTRAINT chat_setups_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id) ON DELETE SET NULL;

--
-- Name: chat_thread_offers chat_thread_offers_acted_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_thread_offers
    ADD CONSTRAINT chat_thread_offers_acted_by_fkey FOREIGN KEY (acted_by) REFERENCES public.users(id) ON DELETE SET NULL;

--
-- Name: chat_thread_offers chat_thread_offers_decision_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_thread_offers
    ADD CONSTRAINT chat_thread_offers_decision_id_fkey FOREIGN KEY (decision_id) REFERENCES public.chat_decisions(id) ON DELETE CASCADE;

--
-- Name: chat_thread_offers chat_thread_offers_hamster_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_thread_offers
    ADD CONSTRAINT chat_thread_offers_hamster_thread_id_fkey FOREIGN KEY (hamster_thread_id) REFERENCES public.workspace_threads(id) ON DELETE SET NULL;

--
-- Name: chat_thread_offers chat_thread_offers_install_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_thread_offers
    ADD CONSTRAINT chat_thread_offers_install_id_fkey FOREIGN KEY (install_id) REFERENCES public.chat_installs(id) ON DELETE CASCADE;

--
-- Name: chat_thread_offers chat_thread_offers_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_thread_offers
    ADD CONSTRAINT chat_thread_offers_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id) ON DELETE CASCADE;

--
-- Name: chat_thread_offers chat_thread_offers_org_id_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_thread_offers
    ADD CONSTRAINT chat_thread_offers_org_id_project_id_fkey FOREIGN KEY (org_id, project_id) REFERENCES public.projects(org_id, id) ON DELETE CASCADE;

--
-- Name: chat_unfurl_targets chat_unfurl_targets_unfurl_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_unfurl_targets
    ADD CONSTRAINT chat_unfurl_targets_unfurl_id_fkey FOREIGN KEY (unfurl_id) REFERENCES public.chat_unfurls(id) ON DELETE CASCADE;

--
-- Name: chat_unfurls chat_unfurls_install_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_unfurls
    ADD CONSTRAINT chat_unfurls_install_id_fkey FOREIGN KEY (install_id) REFERENCES public.chat_installs(id) ON DELETE CASCADE;

--
-- Name: chat_unfurls chat_unfurls_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.chat_unfurls
    ADD CONSTRAINT chat_unfurls_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id) ON DELETE CASCADE;

--
-- Name: commands commands_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.commands
    ADD CONSTRAINT commands_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES public.users(id);

--
-- Name: commands commands_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.commands
    ADD CONSTRAINT commands_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: conversation_ask_cancellations conversation_ask_cancellations_conversation_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.conversation_ask_cancellations
    ADD CONSTRAINT conversation_ask_cancellations_conversation_id_fkey FOREIGN KEY (conversation_id) REFERENCES public.agent_conversations(id) ON DELETE CASCADE;

--
-- Name: conversation_events conversation_events_conversation_id_generation_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.conversation_events
    ADD CONSTRAINT conversation_events_conversation_id_generation_fkey FOREIGN KEY (conversation_id, generation) REFERENCES public.conversation_sessions(conversation_id, generation);

--
-- Name: conversation_question_dismissals conversation_question_dismissals_conversation_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.conversation_question_dismissals
    ADD CONSTRAINT conversation_question_dismissals_conversation_id_fkey FOREIGN KEY (conversation_id) REFERENCES public.agent_conversations(id);

--
-- Name: conversation_question_endings conversation_question_endings_conversation_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.conversation_question_endings
    ADD CONSTRAINT conversation_question_endings_conversation_id_fkey FOREIGN KEY (conversation_id) REFERENCES public.agent_conversations(id) ON DELETE CASCADE;

--
-- Name: conversation_sessions conversation_sessions_conversation_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.conversation_sessions
    ADD CONSTRAINT conversation_sessions_conversation_id_fkey FOREIGN KEY (conversation_id) REFERENCES public.agent_conversations(id);

--
-- Name: desktop_authorizations desktop_authorizations_browser_session_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.desktop_authorizations
    ADD CONSTRAINT desktop_authorizations_browser_session_id_fkey FOREIGN KEY (browser_session_id) REFERENCES public.browser_sessions(id) ON DELETE SET NULL;

--
-- Name: documents documents_document_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.documents
    ADD CONSTRAINT documents_document_id_fkey FOREIGN KEY (document_id) REFERENCES public.resources(id);

--
-- Name: email_confirmations email_confirmations_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.email_confirmations
    ADD CONSTRAINT email_confirmations_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES public.users(id);

--
-- Name: email_confirmations email_confirmations_binding_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.email_confirmations
    ADD CONSTRAINT email_confirmations_binding_id_fkey FOREIGN KEY (binding_id) REFERENCES public.intelligence_channel_bindings(id);

--
-- Name: email_confirmations email_confirmations_event_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.email_confirmations
    ADD CONSTRAINT email_confirmations_event_id_fkey FOREIGN KEY (event_id) REFERENCES public.intelligence_events(id);

--
-- Name: email_confirmations email_confirmations_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.email_confirmations
    ADD CONSTRAINT email_confirmations_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: email_confirmations email_confirmations_resource_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.email_confirmations
    ADD CONSTRAINT email_confirmations_resource_id_fkey FOREIGN KEY (resource_id) REFERENCES public.resources(id);

--
-- Name: external_decision_challenges external_decision_challenges_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.external_decision_challenges
    ADD CONSTRAINT external_decision_challenges_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: external_decision_challenges external_decision_challenges_org_id_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.external_decision_challenges
    ADD CONSTRAINT external_decision_challenges_org_id_project_id_fkey FOREIGN KEY (org_id, project_id) REFERENCES public.projects(org_id, id);

--
-- Name: external_decision_challenges external_decision_challenges_org_id_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.external_decision_challenges
    ADD CONSTRAINT external_decision_challenges_org_id_thread_id_fkey FOREIGN KEY (org_id, thread_id) REFERENCES public.resources(org_id, id);

--
-- Name: external_decision_challenges external_decision_challenges_origin_grant_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.external_decision_challenges
    ADD CONSTRAINT external_decision_challenges_origin_grant_id_fkey FOREIGN KEY (origin_grant_id) REFERENCES public.agent_connections(id);

--
-- Name: external_decision_challenges external_decision_challenges_requester_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.external_decision_challenges
    ADD CONSTRAINT external_decision_challenges_requester_actor_id_fkey FOREIGN KEY (requester_actor_id) REFERENCES public.users(id);

--
-- Name: external_decision_challenges external_decision_challenges_responded_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.external_decision_challenges
    ADD CONSTRAINT external_decision_challenges_responded_by_fkey FOREIGN KEY (responded_by) REFERENCES public.users(id);

--
-- Name: external_decision_challenges external_decision_challenges_respondent_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.external_decision_challenges
    ADD CONSTRAINT external_decision_challenges_respondent_id_fkey FOREIGN KEY (respondent_id) REFERENCES public.users(id);

--
-- Name: external_identities external_identities_user_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.external_identities
    ADD CONSTRAINT external_identities_user_id_fkey FOREIGN KEY (user_id) REFERENCES public.users(id);

--
-- Name: federation_grants federation_grants_identity_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.federation_grants
    ADD CONSTRAINT federation_grants_identity_id_fkey FOREIGN KEY (identity_id) REFERENCES public.federation_identities(id);

--
-- Name: federation_grants federation_grants_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.federation_grants
    ADD CONSTRAINT federation_grants_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: federation_handoffs federation_handoffs_session_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.federation_handoffs
    ADD CONSTRAINT federation_handoffs_session_id_fkey FOREIGN KEY (session_id) REFERENCES public.browser_sessions(id) ON DELETE CASCADE;

--
-- Name: federation_handoffs federation_handoffs_tenant_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.federation_handoffs
    ADD CONSTRAINT federation_handoffs_tenant_id_fkey FOREIGN KEY (tenant_id) REFERENCES public.federation_tenants(tenant_id);

--
-- Name: federation_handoffs federation_handoffs_user_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.federation_handoffs
    ADD CONSTRAINT federation_handoffs_user_id_fkey FOREIGN KEY (user_id) REFERENCES public.users(id);

--
-- Name: federation_identities federation_identities_user_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.federation_identities
    ADD CONSTRAINT federation_identities_user_id_fkey FOREIGN KEY (user_id) REFERENCES public.users(id);

--
-- Name: federation_invitations federation_invitations_accepted_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.federation_invitations
    ADD CONSTRAINT federation_invitations_accepted_by_fkey FOREIGN KEY (accepted_by) REFERENCES public.users(id);

--
-- Name: federation_invitations federation_invitations_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.federation_invitations
    ADD CONSTRAINT federation_invitations_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: federation_tenant_sessions federation_tenant_sessions_session_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.federation_tenant_sessions
    ADD CONSTRAINT federation_tenant_sessions_session_id_fkey FOREIGN KEY (session_id) REFERENCES public.browser_sessions(id) ON DELETE CASCADE;

--
-- Name: federation_tenants federation_tenants_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.federation_tenants
    ADD CONSTRAINT federation_tenants_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: git_authorization_codes git_authorization_codes_connection_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.git_authorization_codes
    ADD CONSTRAINT git_authorization_codes_connection_id_fkey FOREIGN KEY (connection_id) REFERENCES public.git_connections(id) ON DELETE CASCADE;

--
-- Name: git_connections git_connections_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.git_connections
    ADD CONSTRAINT git_connections_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES public.users(id) ON DELETE CASCADE;

--
-- Name: git_device_codes git_device_codes_connection_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.git_device_codes
    ADD CONSTRAINT git_device_codes_connection_id_fkey FOREIGN KEY (connection_id) REFERENCES public.git_connections(id) ON DELETE CASCADE;

--
-- Name: github_device_codes github_device_codes_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.github_device_codes
    ADD CONSTRAINT github_device_codes_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id) ON DELETE CASCADE;

--
-- Name: github_device_codes github_device_codes_user_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.github_device_codes
    ADD CONSTRAINT github_device_codes_user_id_fkey FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE;

--
-- Name: github_flows github_flows_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.github_flows
    ADD CONSTRAINT github_flows_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id) ON DELETE CASCADE;

--
-- Name: github_flows github_flows_user_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.github_flows
    ADD CONSTRAINT github_flows_user_id_fkey FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE;

--
-- Name: github_installations github_installations_connected_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.github_installations
    ADD CONSTRAINT github_installations_connected_by_fkey FOREIGN KEY (connected_by) REFERENCES public.users(id) ON DELETE SET NULL;

--
-- Name: github_installations github_installations_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.github_installations
    ADD CONSTRAINT github_installations_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id) ON DELETE CASCADE;

--
-- Name: identity_administrators identity_administrators_identity_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.identity_administrators
    ADD CONSTRAINT identity_administrators_identity_id_fkey FOREIGN KEY (identity_id) REFERENCES public.external_identities(id);

--
-- Name: identity_enrollment_flows identity_enrollment_flows_session_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.identity_enrollment_flows
    ADD CONSTRAINT identity_enrollment_flows_session_id_fkey FOREIGN KEY (session_id) REFERENCES public.browser_sessions(id) ON DELETE CASCADE;

--
-- Name: identity_invitations identity_invitations_invited_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.identity_invitations
    ADD CONSTRAINT identity_invitations_invited_by_fkey FOREIGN KEY (invited_by) REFERENCES public.users(id);

--
-- Name: identity_invitations identity_invitations_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.identity_invitations
    ADD CONSTRAINT identity_invitations_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: identity_migration_plans identity_migration_plans_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.identity_migration_plans
    ADD CONSTRAINT identity_migration_plans_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: identity_migration_plans identity_migration_plans_session_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.identity_migration_plans
    ADD CONSTRAINT identity_migration_plans_session_id_fkey FOREIGN KEY (session_id) REFERENCES public.browser_sessions(id) ON DELETE CASCADE;

--
-- Name: identity_migration_plans identity_migration_plans_user_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.identity_migration_plans
    ADD CONSTRAINT identity_migration_plans_user_id_fkey FOREIGN KEY (user_id) REFERENCES public.users(id);

--
-- Name: identity_providers identity_providers_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.identity_providers
    ADD CONSTRAINT identity_providers_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: intelligence_channel_bindings intelligence_channel_bindings_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_channel_bindings
    ADD CONSTRAINT intelligence_channel_bindings_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES public.users(id);

--
-- Name: intelligence_channel_bindings intelligence_channel_bindings_created_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_channel_bindings
    ADD CONSTRAINT intelligence_channel_bindings_created_by_fkey FOREIGN KEY (created_by) REFERENCES public.users(id);

--
-- Name: intelligence_channel_bindings intelligence_channel_bindings_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_channel_bindings
    ADD CONSTRAINT intelligence_channel_bindings_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: intelligence_channel_bindings intelligence_channel_bindings_org_id_resource_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_channel_bindings
    ADD CONSTRAINT intelligence_channel_bindings_org_id_resource_id_fkey FOREIGN KEY (org_id, resource_id) REFERENCES public.resources(org_id, id);

--
-- Name: intelligence_channel_cursors intelligence_channel_cursors_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_channel_cursors
    ADD CONSTRAINT intelligence_channel_cursors_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: intelligence_channel_threads intelligence_channel_threads_conversation_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_channel_threads
    ADD CONSTRAINT intelligence_channel_threads_conversation_id_fkey FOREIGN KEY (conversation_id) REFERENCES public.agent_conversations(id);

--
-- Name: intelligence_channel_threads intelligence_channel_threads_initiating_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_channel_threads
    ADD CONSTRAINT intelligence_channel_threads_initiating_actor_id_fkey FOREIGN KEY (initiating_actor_id) REFERENCES public.users(id);

--
-- Name: intelligence_channel_threads intelligence_channel_threads_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_channel_threads
    ADD CONSTRAINT intelligence_channel_threads_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: intelligence_channel_threads intelligence_channel_threads_org_id_resource_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_channel_threads
    ADD CONSTRAINT intelligence_channel_threads_org_id_resource_id_fkey FOREIGN KEY (org_id, resource_id) REFERENCES public.resources(org_id, id);

--
-- Name: intelligence_connection_requests intelligence_connection_requests_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_connection_requests
    ADD CONSTRAINT intelligence_connection_requests_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES public.users(id);

--
-- Name: intelligence_connection_requests intelligence_connection_requests_authorized_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_connection_requests
    ADD CONSTRAINT intelligence_connection_requests_authorized_by_fkey FOREIGN KEY (authorized_by) REFERENCES public.users(id);

--
-- Name: intelligence_connection_requests intelligence_connection_requests_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_connection_requests
    ADD CONSTRAINT intelligence_connection_requests_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: intelligence_connection_requests intelligence_connection_requests_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_connection_requests
    ADD CONSTRAINT intelligence_connection_requests_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id);

--
-- Name: intelligence_context_sources intelligence_context_sources_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_context_sources
    ADD CONSTRAINT intelligence_context_sources_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES public.users(id);

--
-- Name: intelligence_context_sources intelligence_context_sources_conversation_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_context_sources
    ADD CONSTRAINT intelligence_context_sources_conversation_id_fkey FOREIGN KEY (conversation_id) REFERENCES public.agent_conversations(id);

--
-- Name: intelligence_context_sources intelligence_context_sources_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_context_sources
    ADD CONSTRAINT intelligence_context_sources_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: intelligence_edges intelligence_edges_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_edges
    ADD CONSTRAINT intelligence_edges_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES public.users(id);

--
-- Name: intelligence_edges intelligence_edges_from_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_edges
    ADD CONSTRAINT intelligence_edges_from_id_fkey FOREIGN KEY (from_id) REFERENCES public.intelligence_records(resource_id);

--
-- Name: intelligence_edges intelligence_edges_to_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_edges
    ADD CONSTRAINT intelligence_edges_to_id_fkey FOREIGN KEY (to_id) REFERENCES public.resources(id);

--
-- Name: intelligence_events intelligence_events_lease_owner_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_events
    ADD CONSTRAINT intelligence_events_lease_owner_fkey FOREIGN KEY (lease_owner) REFERENCES public.users(id);

--
-- Name: intelligence_events intelligence_events_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_events
    ADD CONSTRAINT intelligence_events_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: intelligence_events intelligence_events_org_id_resource_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_events
    ADD CONSTRAINT intelligence_events_org_id_resource_id_fkey FOREIGN KEY (org_id, resource_id) REFERENCES public.resources(org_id, id);

--
-- Name: intelligence_external_native_sessions intelligence_external_native_sessions_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_external_native_sessions
    ADD CONSTRAINT intelligence_external_native_sessions_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES public.users(id);

--
-- Name: intelligence_external_native_sessions intelligence_external_native_sessions_conversation_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_external_native_sessions
    ADD CONSTRAINT intelligence_external_native_sessions_conversation_id_fkey FOREIGN KEY (conversation_id) REFERENCES public.agent_conversations(id);

--
-- Name: intelligence_external_native_sessions intelligence_external_native_sessions_external_grant_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_external_native_sessions
    ADD CONSTRAINT intelligence_external_native_sessions_external_grant_id_fkey FOREIGN KEY (external_grant_id) REFERENCES public.agent_connections(id);

--
-- Name: intelligence_external_native_sessions intelligence_external_native_sessions_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_external_native_sessions
    ADD CONSTRAINT intelligence_external_native_sessions_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: intelligence_external_native_sessions intelligence_external_native_sessions_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_external_native_sessions
    ADD CONSTRAINT intelligence_external_native_sessions_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id);

--
-- Name: intelligence_goal_evidence intelligence_goal_evidence_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_goal_evidence
    ADD CONSTRAINT intelligence_goal_evidence_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES public.users(id);

--
-- Name: intelligence_goal_evidence intelligence_goal_evidence_goal_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_goal_evidence
    ADD CONSTRAINT intelligence_goal_evidence_goal_id_fkey FOREIGN KEY (goal_id) REFERENCES public.intelligence_records(resource_id);

--
-- Name: intelligence_goal_evidence intelligence_goal_evidence_source_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_goal_evidence
    ADD CONSTRAINT intelligence_goal_evidence_source_id_fkey FOREIGN KEY (source_id) REFERENCES public.resources(id);

--
-- Name: intelligence_guidance_pins intelligence_guidance_pins_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_guidance_pins
    ADD CONSTRAINT intelligence_guidance_pins_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES public.users(id);

--
-- Name: intelligence_guidance_pins intelligence_guidance_pins_conversation_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_guidance_pins
    ADD CONSTRAINT intelligence_guidance_pins_conversation_id_fkey FOREIGN KEY (conversation_id) REFERENCES public.agent_conversations(id);

--
-- Name: intelligence_guidance_pins intelligence_guidance_pins_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_guidance_pins
    ADD CONSTRAINT intelligence_guidance_pins_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: intelligence_guidance_pins intelligence_guidance_pins_skill_id_revision_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_guidance_pins
    ADD CONSTRAINT intelligence_guidance_pins_skill_id_revision_fkey FOREIGN KEY (skill_id, revision) REFERENCES public.intelligence_skill_revisions(skill_id, revision);

--
-- Name: intelligence_native_inputs intelligence_native_inputs_conversation_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_native_inputs
    ADD CONSTRAINT intelligence_native_inputs_conversation_id_fkey FOREIGN KEY (conversation_id) REFERENCES public.agent_conversations(id);

--
-- Name: intelligence_native_inputs intelligence_native_inputs_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_native_inputs
    ADD CONSTRAINT intelligence_native_inputs_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: intelligence_native_inputs intelligence_native_inputs_org_id_target_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_native_inputs
    ADD CONSTRAINT intelligence_native_inputs_org_id_target_id_fkey FOREIGN KEY (org_id, target_id) REFERENCES public.resources(org_id, id);

--
-- Name: intelligence_native_inputs intelligence_native_inputs_replied_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_native_inputs
    ADD CONSTRAINT intelligence_native_inputs_replied_by_fkey FOREIGN KEY (replied_by) REFERENCES public.users(id);

--
-- Name: intelligence_native_inputs intelligence_native_inputs_respondent_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_native_inputs
    ADD CONSTRAINT intelligence_native_inputs_respondent_id_fkey FOREIGN KEY (respondent_id) REFERENCES public.users(id);

--
-- Name: intelligence_organization_outbound_connections intelligence_organization_outbou_org_id_initial_binding_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_organization_outbound_connections
    ADD CONSTRAINT intelligence_organization_outbou_org_id_initial_binding_id_fkey FOREIGN KEY (org_id, initial_binding_id) REFERENCES public.intelligence_outbound_connections(org_id, id) DEFERRABLE INITIALLY DEFERRED;

--
-- Name: intelligence_organization_outbound_connections intelligence_organization_outbound_connec_org_id_source_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_organization_outbound_connections
    ADD CONSTRAINT intelligence_organization_outbound_connec_org_id_source_id_fkey FOREIGN KEY (org_id, source_id) REFERENCES public.resources(org_id, id);

--
-- Name: intelligence_organization_outbound_connections intelligence_organization_outbound_connectio_authorized_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_organization_outbound_connections
    ADD CONSTRAINT intelligence_organization_outbound_connectio_authorized_by_fkey FOREIGN KEY (authorized_by) REFERENCES public.users(id);

--
-- Name: intelligence_organization_outbound_connections intelligence_organization_outbound_connection_requested_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_organization_outbound_connections
    ADD CONSTRAINT intelligence_organization_outbound_connection_requested_by_fkey FOREIGN KEY (requested_by) REFERENCES public.users(id);

--
-- Name: intelligence_organization_outbound_connections intelligence_organization_outbound_connections_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_organization_outbound_connections
    ADD CONSTRAINT intelligence_organization_outbound_connections_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: intelligence_outbound_connections intelligence_outbound_connections_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_outbound_connections
    ADD CONSTRAINT intelligence_outbound_connections_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES public.users(id);

--
-- Name: intelligence_outbound_connections intelligence_outbound_connections_conversation_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_outbound_connections
    ADD CONSTRAINT intelligence_outbound_connections_conversation_id_fkey FOREIGN KEY (conversation_id) REFERENCES public.agent_conversations(id);

--
-- Name: intelligence_outbound_connections intelligence_outbound_connections_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_outbound_connections
    ADD CONSTRAINT intelligence_outbound_connections_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: intelligence_outbound_connections intelligence_outbound_connections_org_id_target_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_outbound_connections
    ADD CONSTRAINT intelligence_outbound_connections_org_id_target_id_fkey FOREIGN KEY (org_id, target_id) REFERENCES public.resources(org_id, id);

--
-- Name: intelligence_outbound_connections intelligence_outbound_connections_owner_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_outbound_connections
    ADD CONSTRAINT intelligence_outbound_connections_owner_id_fkey FOREIGN KEY (owner_id) REFERENCES public.users(id);

--
-- Name: intelligence_records intelligence_records_resource_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_records
    ADD CONSTRAINT intelligence_records_resource_id_fkey FOREIGN KEY (resource_id) REFERENCES public.resources(id);

--
-- Name: intelligence_records intelligence_records_source_resource_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_records
    ADD CONSTRAINT intelligence_records_source_resource_id_fkey FOREIGN KEY (source_resource_id) REFERENCES public.resources(id);

--
-- Name: intelligence_records intelligence_records_supersedes_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_records
    ADD CONSTRAINT intelligence_records_supersedes_id_fkey FOREIGN KEY (supersedes_id) REFERENCES public.intelligence_records(resource_id);

--
-- Name: intelligence_repository_sources intelligence_repository_sources_access_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_repository_sources
    ADD CONSTRAINT intelligence_repository_sources_access_project_id_fkey FOREIGN KEY (access_project_id) REFERENCES public.projects(id);

--
-- Name: intelligence_repository_sources intelligence_repository_sources_conversation_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_repository_sources
    ADD CONSTRAINT intelligence_repository_sources_conversation_id_fkey FOREIGN KEY (conversation_id) REFERENCES public.agent_conversations(id) ON DELETE CASCADE;

--
-- Name: intelligence_skill_revisions intelligence_skill_revisions_authored_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_skill_revisions
    ADD CONSTRAINT intelligence_skill_revisions_authored_by_fkey FOREIGN KEY (authored_by) REFERENCES public.users(id);

--
-- Name: intelligence_skill_revisions intelligence_skill_revisions_skill_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_skill_revisions
    ADD CONSTRAINT intelligence_skill_revisions_skill_id_fkey FOREIGN KEY (skill_id) REFERENCES public.intelligence_skills(resource_id);

--
-- Name: intelligence_skills intelligence_skills_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_skills
    ADD CONSTRAINT intelligence_skills_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: intelligence_skills intelligence_skills_org_id_resource_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_skills
    ADD CONSTRAINT intelligence_skills_org_id_resource_id_fkey FOREIGN KEY (org_id, resource_id) REFERENCES public.resources(org_id, id);

--
-- Name: intelligence_skills intelligence_skills_resource_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_skills
    ADD CONSTRAINT intelligence_skills_resource_id_fkey FOREIGN KEY (resource_id) REFERENCES public.resources(id);

--
-- Name: intelligence_specialists intelligence_specialists_conversation_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_specialists
    ADD CONSTRAINT intelligence_specialists_conversation_id_fkey FOREIGN KEY (conversation_id) REFERENCES public.agent_conversations(id);

--
-- Name: intelligence_specialists intelligence_specialists_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_specialists
    ADD CONSTRAINT intelligence_specialists_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: knowledge_draft_checkpoints knowledge_draft_checkpoints_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.knowledge_draft_checkpoints
    ADD CONSTRAINT knowledge_draft_checkpoints_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES public.users(id);

--
-- Name: knowledge_draft_checkpoints knowledge_draft_checkpoints_conversation_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.knowledge_draft_checkpoints
    ADD CONSTRAINT knowledge_draft_checkpoints_conversation_id_fkey FOREIGN KEY (conversation_id) REFERENCES public.agent_conversations(id);

--
-- Name: knowledge_draft_checkpoints knowledge_draft_checkpoints_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.knowledge_draft_checkpoints
    ADD CONSTRAINT knowledge_draft_checkpoints_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id);

--
-- Name: knowledge_file_acceptances knowledge_file_acceptances_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.knowledge_file_acceptances
    ADD CONSTRAINT knowledge_file_acceptances_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES public.users(id);

--
-- Name: knowledge_file_acceptances knowledge_file_acceptances_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.knowledge_file_acceptances
    ADD CONSTRAINT knowledge_file_acceptances_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.resources(id);

--
-- Name: knowledge_file_acceptances knowledge_file_acceptances_project_id_result_revision_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.knowledge_file_acceptances
    ADD CONSTRAINT knowledge_file_acceptances_project_id_result_revision_fkey FOREIGN KEY (project_id, result_revision) REFERENCES public.knowledge_file_publications(project_id, revision);

--
-- Name: knowledge_file_acceptances knowledge_file_acceptances_project_id_revision_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.knowledge_file_acceptances
    ADD CONSTRAINT knowledge_file_acceptances_project_id_revision_fkey FOREIGN KEY (project_id, revision) REFERENCES public.knowledge_file_publications(project_id, revision);

--
-- Name: knowledge_file_acceptances knowledge_file_acceptances_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.knowledge_file_acceptances
    ADD CONSTRAINT knowledge_file_acceptances_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.workspace_threads(id);

--
-- Name: knowledge_file_heads knowledge_file_heads_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.knowledge_file_heads
    ADD CONSTRAINT knowledge_file_heads_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.resources(id);

--
-- Name: knowledge_file_proposals knowledge_file_proposals_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.knowledge_file_proposals
    ADD CONSTRAINT knowledge_file_proposals_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.resources(id);

--
-- Name: knowledge_file_proposals knowledge_file_proposals_project_id_revision_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.knowledge_file_proposals
    ADD CONSTRAINT knowledge_file_proposals_project_id_revision_fkey FOREIGN KEY (project_id, revision) REFERENCES public.knowledge_file_publications(project_id, revision);

--
-- Name: knowledge_file_proposals knowledge_file_proposals_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.knowledge_file_proposals
    ADD CONSTRAINT knowledge_file_proposals_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.workspace_threads(id);

--
-- Name: knowledge_file_publications knowledge_file_publications_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.knowledge_file_publications
    ADD CONSTRAINT knowledge_file_publications_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES public.users(id);

--
-- Name: knowledge_file_publications knowledge_file_publications_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.knowledge_file_publications
    ADD CONSTRAINT knowledge_file_publications_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.resources(id);

--
-- Name: knowledge_maintenance_projects knowledge_maintenance_projects_granted_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.knowledge_maintenance_projects
    ADD CONSTRAINT knowledge_maintenance_projects_granted_by_fkey FOREIGN KEY (granted_by) REFERENCES public.users(id);

--
-- Name: knowledge_maintenance_projects knowledge_maintenance_projects_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.knowledge_maintenance_projects
    ADD CONSTRAINT knowledge_maintenance_projects_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.resources(id) ON DELETE CASCADE;

--
-- Name: knowledge_maintenance_reviews knowledge_maintenance_reviews_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.knowledge_maintenance_reviews
    ADD CONSTRAINT knowledge_maintenance_reviews_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.resources(id) ON DELETE CASCADE;

--
-- Name: knowledge_maintenance_runs knowledge_maintenance_runs_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.knowledge_maintenance_runs
    ADD CONSTRAINT knowledge_maintenance_runs_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.resources(id) ON DELETE CASCADE;

--
-- Name: knowledge_maintenance_runs knowledge_maintenance_runs_requested_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.knowledge_maintenance_runs
    ADD CONSTRAINT knowledge_maintenance_runs_requested_by_fkey FOREIGN KEY (requested_by) REFERENCES public.users(id);

--
-- Name: local_auth_grants local_auth_grants_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.local_auth_grants
    ADD CONSTRAINT local_auth_grants_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: local_auth_grants local_auth_grants_user_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.local_auth_grants
    ADD CONSTRAINT local_auth_grants_user_id_fkey FOREIGN KEY (user_id) REFERENCES public.local_credentials(user_id);

--
-- Name: local_credentials local_credentials_user_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.local_credentials
    ADD CONSTRAINT local_credentials_user_id_fkey FOREIGN KEY (user_id) REFERENCES public.users(id);

--
-- Name: managed_tenant_activity_events managed_tenant_activity_events_tenant_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.managed_tenant_activity_events
    ADD CONSTRAINT managed_tenant_activity_events_tenant_id_fkey FOREIGN KEY (tenant_id) REFERENCES public.managed_tenant_activity(tenant_id) ON DELETE CASCADE;

--
-- Name: mcp_event_observations mcp_event_observations_subscription_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.mcp_event_observations
    ADD CONSTRAINT mcp_event_observations_subscription_id_fkey FOREIGN KEY (subscription_id) REFERENCES public.mcp_event_subscriptions(id) ON DELETE CASCADE;

--
-- Name: mcp_event_subscriptions mcp_event_subscriptions_grant_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.mcp_event_subscriptions
    ADD CONSTRAINT mcp_event_subscriptions_grant_id_fkey FOREIGN KEY (grant_id) REFERENCES public.agent_connections(id) ON DELETE CASCADE;

--
-- Name: mcp_event_verifications mcp_event_verifications_grant_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.mcp_event_verifications
    ADD CONSTRAINT mcp_event_verifications_grant_id_fkey FOREIGN KEY (grant_id) REFERENCES public.agent_connections(id) ON DELETE CASCADE;

--
-- Name: mcp_feedback mcp_feedback_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.mcp_feedback
    ADD CONSTRAINT mcp_feedback_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES public.users(id) ON DELETE CASCADE;

--
-- Name: mcp_feedback mcp_feedback_org_id_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.mcp_feedback
    ADD CONSTRAINT mcp_feedback_org_id_project_id_fkey FOREIGN KEY (org_id, project_id) REFERENCES public.projects(org_id, id) ON DELETE CASCADE;

--
-- Name: media_attachments media_attachments_attached_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.media_attachments
    ADD CONSTRAINT media_attachments_attached_by_fkey FOREIGN KEY (attached_by) REFERENCES public.users(id);

--
-- Name: media_attachments media_attachments_media_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.media_attachments
    ADD CONSTRAINT media_attachments_media_id_fkey FOREIGN KEY (media_id) REFERENCES public.media(id);

--
-- Name: media_attachments media_attachments_removed_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.media_attachments
    ADD CONSTRAINT media_attachments_removed_by_fkey FOREIGN KEY (removed_by) REFERENCES public.users(id);

--
-- Name: media_links media_links_grant_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.media_links
    ADD CONSTRAINT media_links_grant_id_fkey FOREIGN KEY (grant_id) REFERENCES public.agent_connections(id) ON DELETE CASCADE;

--
-- Name: media_links media_links_media_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.media_links
    ADD CONSTRAINT media_links_media_id_fkey FOREIGN KEY (media_id) REFERENCES public.media(id) ON DELETE CASCADE;

--
-- Name: media_links media_links_member_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.media_links
    ADD CONSTRAINT media_links_member_id_fkey FOREIGN KEY (member_id) REFERENCES public.users(id);

--
-- Name: media media_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.media
    ADD CONSTRAINT media_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: media media_poster_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.media
    ADD CONSTRAINT media_poster_id_fkey FOREIGN KEY (poster_id) REFERENCES public.media(id);

--
-- Name: media media_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.media
    ADD CONSTRAINT media_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id);

--
-- Name: media media_uploader_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.media
    ADD CONSTRAINT media_uploader_id_fkey FOREIGN KEY (uploader_id) REFERENCES public.users(id);

--
-- Name: member_coding_subscriptions member_coding_subscriptions_user_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.member_coding_subscriptions
    ADD CONSTRAINT member_coding_subscriptions_user_id_fkey FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE;

--
-- Name: member_connect_choices member_connect_choices_member_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.member_connect_choices
    ADD CONSTRAINT member_connect_choices_member_id_fkey FOREIGN KEY (member_id) REFERENCES public.users(id) ON DELETE CASCADE;

--
-- Name: member_connect_choices member_connect_choices_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.member_connect_choices
    ADD CONSTRAINT member_connect_choices_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id) ON DELETE CASCADE;

--
-- Name: member_github_accounts member_github_accounts_user_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.member_github_accounts
    ADD CONSTRAINT member_github_accounts_user_id_fkey FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE;

--
-- Name: member_notification_profiles member_notification_profiles_member_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.member_notification_profiles
    ADD CONSTRAINT member_notification_profiles_member_id_fkey FOREIGN KEY (member_id) REFERENCES public.users(id) ON DELETE CASCADE;

--
-- Name: member_notification_profiles member_notification_profiles_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.member_notification_profiles
    ADD CONSTRAINT member_notification_profiles_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id) ON DELETE CASCADE;

--
-- Name: member_update_choices member_update_choices_member_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.member_update_choices
    ADD CONSTRAINT member_update_choices_member_id_fkey FOREIGN KEY (member_id) REFERENCES public.users(id) ON DELETE CASCADE;

--
-- Name: member_update_choices member_update_choices_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.member_update_choices
    ADD CONSTRAINT member_update_choices_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id) ON DELETE CASCADE;

--
-- Name: memberships memberships_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.memberships
    ADD CONSTRAINT memberships_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: memberships memberships_user_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.memberships
    ADD CONSTRAINT memberships_user_id_fkey FOREIGN KEY (user_id) REFERENCES public.users(id);

--
-- Name: memory_dream_owners memory_dream_owners_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.memory_dream_owners
    ADD CONSTRAINT memory_dream_owners_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: memory_dream_owners memory_dream_owners_owner_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.memory_dream_owners
    ADD CONSTRAINT memory_dream_owners_owner_id_fkey FOREIGN KEY (owner_id) REFERENCES public.users(id);

--
-- Name: memory_dream_runs memory_dream_runs_org_id_owner_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.memory_dream_runs
    ADD CONSTRAINT memory_dream_runs_org_id_owner_id_fkey FOREIGN KEY (org_id, owner_id) REFERENCES public.memory_dream_owners(org_id, owner_id);

--
-- Name: memory_evidence memory_evidence_org_id_owner_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.memory_evidence
    ADD CONSTRAINT memory_evidence_org_id_owner_id_fkey FOREIGN KEY (org_id, owner_id) REFERENCES public.memory_dream_owners(org_id, owner_id);

--
-- Name: memory_fact_index memory_fact_index_org_id_owner_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.memory_fact_index
    ADD CONSTRAINT memory_fact_index_org_id_owner_id_fkey FOREIGN KEY (org_id, owner_id) REFERENCES public.memory_heads(org_id, owner_id);

--
-- Name: memory_heads memory_heads_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.memory_heads
    ADD CONSTRAINT memory_heads_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: memory_heads memory_heads_owner_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.memory_heads
    ADD CONSTRAINT memory_heads_owner_id_fkey FOREIGN KEY (owner_id) REFERENCES public.users(id);

--
-- Name: memory_lesson_offers memory_lesson_offers_run_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.memory_lesson_offers
    ADD CONSTRAINT memory_lesson_offers_run_id_fkey FOREIGN KEY (run_id) REFERENCES public.memory_dream_runs(id);

--
-- Name: memory_publications memory_publications_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.memory_publications
    ADD CONSTRAINT memory_publications_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES public.users(id);

--
-- Name: memory_publications memory_publications_org_id_owner_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.memory_publications
    ADD CONSTRAINT memory_publications_org_id_owner_id_fkey FOREIGN KEY (org_id, owner_id) REFERENCES public.memory_heads(org_id, owner_id);

--
-- Name: memory_suppressions memory_suppressions_forgotten_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.memory_suppressions
    ADD CONSTRAINT memory_suppressions_forgotten_by_fkey FOREIGN KEY (forgotten_by) REFERENCES public.users(id);

--
-- Name: memory_suppressions memory_suppressions_org_id_owner_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.memory_suppressions
    ADD CONSTRAINT memory_suppressions_org_id_owner_id_fkey FOREIGN KEY (org_id, owner_id) REFERENCES public.memory_heads(org_id, owner_id);

--
-- Name: memory_suppressions memory_suppressions_restored_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.memory_suppressions
    ADD CONSTRAINT memory_suppressions_restored_by_fkey FOREIGN KEY (restored_by) REFERENCES public.users(id);

--
-- Name: model_aggregate_budgets model_aggregate_budgets_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.model_aggregate_budgets
    ADD CONSTRAINT model_aggregate_budgets_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: model_call_permits model_call_permits_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.model_call_permits
    ADD CONSTRAINT model_call_permits_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES public.users(id);

--
-- Name: model_call_permits model_call_permits_aggregate_budget_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.model_call_permits
    ADD CONSTRAINT model_call_permits_aggregate_budget_id_fkey FOREIGN KEY (aggregate_budget_id) REFERENCES public.model_aggregate_budgets(id);

--
-- Name: model_call_permits model_call_permits_conversation_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.model_call_permits
    ADD CONSTRAINT model_call_permits_conversation_id_fkey FOREIGN KEY (conversation_id) REFERENCES public.agent_conversations(id);

--
-- Name: model_call_permits model_call_permits_interactive_budget_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.model_call_permits
    ADD CONSTRAINT model_call_permits_interactive_budget_id_fkey FOREIGN KEY (interactive_budget_id) REFERENCES public.model_interactive_budgets(id);

--
-- Name: model_call_permits model_call_permits_org_id_connection_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.model_call_permits
    ADD CONSTRAINT model_call_permits_org_id_connection_id_fkey FOREIGN KEY (org_id, connection_id) REFERENCES public.model_connections(org_id, id);

--
-- Name: model_call_permits model_call_permits_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.model_call_permits
    ADD CONSTRAINT model_call_permits_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: model_call_permits model_call_permits_provider_connection_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.model_call_permits
    ADD CONSTRAINT model_call_permits_provider_connection_id_fkey FOREIGN KEY (provider_connection_id) REFERENCES public.provider_connections(id) NOT VALID;

--
-- Name: model_connections model_connections_authorized_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.model_connections
    ADD CONSTRAINT model_connections_authorized_by_fkey FOREIGN KEY (authorized_by) REFERENCES public.users(id);

--
-- Name: model_connections model_connections_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.model_connections
    ADD CONSTRAINT model_connections_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: model_interactive_budgets model_interactive_budgets_conversation_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.model_interactive_budgets
    ADD CONSTRAINT model_interactive_budgets_conversation_id_fkey FOREIGN KEY (conversation_id) REFERENCES public.agent_conversations(id);

--
-- Name: model_interactive_budgets model_interactive_budgets_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.model_interactive_budgets
    ADD CONSTRAINT model_interactive_budgets_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: our_git_repositories our_git_repositories_access_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.our_git_repositories
    ADD CONSTRAINT our_git_repositories_access_project_id_fkey FOREIGN KEY (access_project_id) REFERENCES public.projects(id) NOT VALID;

--
-- Name: our_git_repositories our_git_repositories_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.our_git_repositories
    ADD CONSTRAINT our_git_repositories_id_fkey FOREIGN KEY (id) REFERENCES public.provider_connections(id);

--
-- Name: our_git_repositories our_git_repositories_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.our_git_repositories
    ADD CONSTRAINT our_git_repositories_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id) ON DELETE CASCADE;

--
-- Name: intelligence_outbound_connections outbound_organization_connection; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.intelligence_outbound_connections
    ADD CONSTRAINT outbound_organization_connection FOREIGN KEY (org_id, organization_connection_id) REFERENCES public.intelligence_organization_outbound_connections(org_id, id) DEFERRABLE INITIALLY DEFERRED;

--
-- Name: project_build_candidates project_build_candidates_connection_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.project_build_candidates
    ADD CONSTRAINT project_build_candidates_connection_id_fkey FOREIGN KEY (connection_id) REFERENCES public.provider_connections(id);

--
-- Name: project_build_candidates project_build_candidates_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.project_build_candidates
    ADD CONSTRAINT project_build_candidates_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id);

--
-- Name: project_build_connections project_build_connections_connection_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.project_build_connections
    ADD CONSTRAINT project_build_connections_connection_id_fkey FOREIGN KEY (connection_id) REFERENCES public.provider_connections(id);

--
-- Name: project_build_connections project_build_connections_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.project_build_connections
    ADD CONSTRAINT project_build_connections_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id);

--
-- Name: project_build_connections project_build_connections_updated_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.project_build_connections
    ADD CONSTRAINT project_build_connections_updated_by_fkey FOREIGN KEY (updated_by) REFERENCES public.users(id);

--
-- Name: project_dependency_preparations project_dependency_preparations_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.project_dependency_preparations
    ADD CONSTRAINT project_dependency_preparations_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id) ON DELETE CASCADE;

--
-- Name: project_repositories project_repositories_added_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.project_repositories
    ADD CONSTRAINT project_repositories_added_by_fkey FOREIGN KEY (added_by) REFERENCES public.users(id) ON DELETE SET NULL;

--
-- Name: project_repositories project_repositories_org_id_installation_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.project_repositories
    ADD CONSTRAINT project_repositories_org_id_installation_id_fkey FOREIGN KEY (org_id, installation_id) REFERENCES public.github_installations(org_id, installation_id) ON DELETE CASCADE;

--
-- Name: project_repositories project_repositories_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.project_repositories
    ADD CONSTRAINT project_repositories_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id) ON DELETE CASCADE;

--
-- Name: project_snapshot_trials project_snapshot_trials_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.project_snapshot_trials
    ADD CONSTRAINT project_snapshot_trials_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id) ON DELETE CASCADE;

--
-- Name: project_snapshot_trials project_snapshot_trials_requested_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.project_snapshot_trials
    ADD CONSTRAINT project_snapshot_trials_requested_by_fkey FOREIGN KEY (requested_by) REFERENCES public.users(id) ON DELETE SET NULL;

--
-- Name: project_snapshot_trials project_snapshot_trials_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.project_snapshot_trials
    ADD CONSTRAINT project_snapshot_trials_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.team_work(thread_id) ON DELETE SET NULL;

--
-- Name: project_snapshots project_snapshots_build_requested_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.project_snapshots
    ADD CONSTRAINT project_snapshots_build_requested_by_fkey FOREIGN KEY (build_requested_by) REFERENCES public.users(id) ON DELETE SET NULL;

--
-- Name: project_snapshots project_snapshots_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.project_snapshots
    ADD CONSTRAINT project_snapshots_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id) ON DELETE CASCADE;

--
-- Name: project_telemetry_scopes project_telemetry_scopes_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.project_telemetry_scopes
    ADD CONSTRAINT project_telemetry_scopes_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id) ON DELETE CASCADE;

--
-- Name: project_variables project_variables_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.project_variables
    ADD CONSTRAINT project_variables_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id) ON DELETE CASCADE;

--
-- Name: project_variables project_variables_updated_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.project_variables
    ADD CONSTRAINT project_variables_updated_by_fkey FOREIGN KEY (updated_by) REFERENCES public.users(id) ON DELETE SET NULL;

--
-- Name: projects projects_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.projects
    ADD CONSTRAINT projects_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: projects projects_org_id_unit_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.projects
    ADD CONSTRAINT projects_org_id_unit_id_fkey FOREIGN KEY (org_id, unit_id) REFERENCES public.business_units(org_id, id);

--
-- Name: provider_connections provider_connections_created_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.provider_connections
    ADD CONSTRAINT provider_connections_created_by_fkey FOREIGN KEY (created_by) REFERENCES public.users(id);

--
-- Name: provider_connections provider_connections_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.provider_connections
    ADD CONSTRAINT provider_connections_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: provider_connections provider_connections_owner_user_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.provider_connections
    ADD CONSTRAINT provider_connections_owner_user_id_fkey FOREIGN KEY (owner_user_id) REFERENCES public.users(id);

--
-- Name: provider_model_calls provider_model_calls_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.provider_model_calls
    ADD CONSTRAINT provider_model_calls_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES public.users(id);

--
-- Name: provider_model_calls provider_model_calls_aggregate_budget_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.provider_model_calls
    ADD CONSTRAINT provider_model_calls_aggregate_budget_id_fkey FOREIGN KEY (aggregate_budget_id) REFERENCES public.model_aggregate_budgets(id);

--
-- Name: provider_model_calls provider_model_calls_budget_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.provider_model_calls
    ADD CONSTRAINT provider_model_calls_budget_id_fkey FOREIGN KEY (budget_id) REFERENCES public.model_interactive_budgets(id);

--
-- Name: provider_model_calls provider_model_calls_connection_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.provider_model_calls
    ADD CONSTRAINT provider_model_calls_connection_id_fkey FOREIGN KEY (connection_id) REFERENCES public.provider_connections(id);

--
-- Name: provider_model_calls provider_model_calls_conversation_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.provider_model_calls
    ADD CONSTRAINT provider_model_calls_conversation_id_fkey FOREIGN KEY (conversation_id) REFERENCES public.agent_conversations(id);

--
-- Name: provider_model_calls provider_model_calls_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.provider_model_calls
    ADD CONSTRAINT provider_model_calls_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: provider_model_defaults provider_model_defaults_connection_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.provider_model_defaults
    ADD CONSTRAINT provider_model_defaults_connection_id_fkey FOREIGN KEY (connection_id) REFERENCES public.provider_connections(id);

--
-- Name: provider_model_defaults provider_model_defaults_owner_user_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.provider_model_defaults
    ADD CONSTRAINT provider_model_defaults_owner_user_id_fkey FOREIGN KEY (owner_user_id) REFERENCES public.users(id);

--
-- Name: provider_model_defaults provider_model_defaults_updated_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.provider_model_defaults
    ADD CONSTRAINT provider_model_defaults_updated_by_fkey FOREIGN KEY (updated_by) REFERENCES public.users(id);

--
-- Name: resources resources_creator_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resources
    ADD CONSTRAINT resources_creator_id_fkey FOREIGN KEY (creator_id) REFERENCES public.users(id);

--
-- Name: resources resources_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resources
    ADD CONSTRAINT resources_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: resources resources_org_id_parent_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resources
    ADD CONSTRAINT resources_org_id_parent_id_fkey FOREIGN KEY (org_id, parent_id) REFERENCES public.resources(org_id, id);

--
-- Name: resources resources_org_id_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resources
    ADD CONSTRAINT resources_org_id_project_id_fkey FOREIGN KEY (org_id, project_id) REFERENCES public.projects(org_id, id);

--
-- Name: sandbox_access_bindings sandbox_access_bindings_org_id_conversation_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.sandbox_access_bindings
    ADD CONSTRAINT sandbox_access_bindings_org_id_conversation_id_fkey FOREIGN KEY (org_id, conversation_id) REFERENCES public.resources(org_id, id);

--
-- Name: sandbox_access_bindings sandbox_access_bindings_org_id_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.sandbox_access_bindings
    ADD CONSTRAINT sandbox_access_bindings_org_id_project_id_fkey FOREIGN KEY (org_id, project_id) REFERENCES public.projects(org_id, id);

--
-- Name: sandbox_access_bindings sandbox_access_bindings_org_id_resource_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.sandbox_access_bindings
    ADD CONSTRAINT sandbox_access_bindings_org_id_resource_id_fkey FOREIGN KEY (org_id, resource_id) REFERENCES public.resources(org_id, id);

--
-- Name: signals_discovery_cursors signals_discovery_cursors_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.signals_discovery_cursors
    ADD CONSTRAINT signals_discovery_cursors_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id) ON DELETE CASCADE;

--
-- Name: signals_discovery_jobs signals_discovery_jobs_conversation_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.signals_discovery_jobs
    ADD CONSTRAINT signals_discovery_jobs_conversation_id_fkey FOREIGN KEY (conversation_id) REFERENCES public.agent_conversations(id) ON DELETE SET NULL;

--
-- Name: signals_discovery_jobs signals_discovery_jobs_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.signals_discovery_jobs
    ADD CONSTRAINT signals_discovery_jobs_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id) ON DELETE CASCADE;

--
-- Name: signals_discovery_jobs signals_discovery_jobs_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.signals_discovery_jobs
    ADD CONSTRAINT signals_discovery_jobs_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id) ON DELETE CASCADE;

--
-- Name: signals_discovery_jobs signals_discovery_jobs_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.signals_discovery_jobs
    ADD CONSTRAINT signals_discovery_jobs_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.workspace_threads(id) ON DELETE SET NULL;

--
-- Name: signals_discovery_settings signals_discovery_settings_grant_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.signals_discovery_settings
    ADD CONSTRAINT signals_discovery_settings_grant_id_fkey FOREIGN KEY (grant_id) REFERENCES public.agent_connections(id);

--
-- Name: signals_discovery_settings signals_discovery_settings_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.signals_discovery_settings
    ADD CONSTRAINT signals_discovery_settings_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: signals_discovery_settings signals_discovery_settings_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.signals_discovery_settings
    ADD CONSTRAINT signals_discovery_settings_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id) ON DELETE CASCADE;

--
-- Name: signals_discovery_settings signals_discovery_settings_updated_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.signals_discovery_settings
    ADD CONSTRAINT signals_discovery_settings_updated_by_fkey FOREIGN KEY (updated_by) REFERENCES public.users(id);

--
-- Name: slack_alignment_cards slack_alignment_cards_install_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.slack_alignment_cards
    ADD CONSTRAINT slack_alignment_cards_install_id_fkey FOREIGN KEY (install_id) REFERENCES public.chat_installs(id) ON DELETE CASCADE;

--
-- Name: slack_alignment_cards slack_alignment_cards_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.slack_alignment_cards
    ADD CONSTRAINT slack_alignment_cards_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id) ON DELETE CASCADE;

--
-- Name: slack_alignment_project_channels slack_alignment_project_channels_install_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.slack_alignment_project_channels
    ADD CONSTRAINT slack_alignment_project_channels_install_id_fkey FOREIGN KEY (install_id) REFERENCES public.chat_installs(id) ON DELETE CASCADE;

--
-- Name: slack_alignment_project_channels slack_alignment_project_channels_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.slack_alignment_project_channels
    ADD CONSTRAINT slack_alignment_project_channels_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id) ON DELETE CASCADE;

--
-- Name: slack_thread_list_events slack_thread_list_events_install_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.slack_thread_list_events
    ADD CONSTRAINT slack_thread_list_events_install_id_fkey FOREIGN KEY (install_id) REFERENCES public.chat_installs(id) ON DELETE CASCADE;

--
-- Name: slack_thread_list_media slack_thread_list_media_install_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.slack_thread_list_media
    ADD CONSTRAINT slack_thread_list_media_install_id_fkey FOREIGN KEY (install_id) REFERENCES public.chat_installs(id) ON DELETE CASCADE;

--
-- Name: slack_thread_list_project_channels slack_thread_list_project_channels_install_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.slack_thread_list_project_channels
    ADD CONSTRAINT slack_thread_list_project_channels_install_id_fkey FOREIGN KEY (install_id) REFERENCES public.chat_installs(id) ON DELETE CASCADE;

--
-- Name: slack_thread_list_project_channels slack_thread_list_project_channels_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.slack_thread_list_project_channels
    ADD CONSTRAINT slack_thread_list_project_channels_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id) ON DELETE CASCADE;

--
-- Name: slack_thread_list_rows slack_thread_list_rows_install_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.slack_thread_list_rows
    ADD CONSTRAINT slack_thread_list_rows_install_id_fkey FOREIGN KEY (install_id) REFERENCES public.chat_installs(id) ON DELETE CASCADE;

--
-- Name: slack_thread_list_stop_notices slack_thread_list_stop_notices_install_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.slack_thread_list_stop_notices
    ADD CONSTRAINT slack_thread_list_stop_notices_install_id_fkey FOREIGN KEY (install_id) REFERENCES public.chat_installs(id) ON DELETE CASCADE;

--
-- Name: source_change_conflicts source_change_conflicts_first_change_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_change_conflicts
    ADD CONSTRAINT source_change_conflicts_first_change_fkey FOREIGN KEY (first_change) REFERENCES public.source_submissions(id) ON DELETE CASCADE;

--
-- Name: source_change_conflicts source_change_conflicts_second_change_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_change_conflicts
    ADD CONSTRAINT source_change_conflicts_second_change_fkey FOREIGN KEY (second_change) REFERENCES public.source_submissions(id) ON DELETE CASCADE;

--
-- Name: source_change_landings source_change_landings_repository_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_change_landings
    ADD CONSTRAINT source_change_landings_repository_id_fkey FOREIGN KEY (repository_id) REFERENCES public.our_git_repositories(id) ON DELETE CASCADE;

--
-- Name: source_change_patches source_change_patches_repository_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_change_patches
    ADD CONSTRAINT source_change_patches_repository_id_fkey FOREIGN KEY (repository_id) REFERENCES public.our_git_repositories(id) ON DELETE CASCADE;

--
-- Name: source_commit_edges source_commit_edges_repository_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_commit_edges
    ADD CONSTRAINT source_commit_edges_repository_id_fkey FOREIGN KEY (repository_id) REFERENCES public.our_git_repositories(id) ON DELETE CASCADE;

--
-- Name: source_export_pulls source_export_pulls_repository_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_export_pulls
    ADD CONSTRAINT source_export_pulls_repository_id_fkey FOREIGN KEY (repository_id) REFERENCES public.source_export_targets(repository_id) ON DELETE CASCADE;

--
-- Name: source_export_targets source_export_targets_created_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_export_targets
    ADD CONSTRAINT source_export_targets_created_by_fkey FOREIGN KEY (created_by) REFERENCES public.users(id);

--
-- Name: source_export_targets source_export_targets_import_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_export_targets
    ADD CONSTRAINT source_export_targets_import_by_fkey FOREIGN KEY (import_by) REFERENCES public.users(id);

--
-- Name: source_export_targets source_export_targets_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_export_targets
    ADD CONSTRAINT source_export_targets_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id) ON DELETE CASCADE;

--
-- Name: source_export_targets source_export_targets_repository_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_export_targets
    ADD CONSTRAINT source_export_targets_repository_id_fkey FOREIGN KEY (repository_id) REFERENCES public.our_git_repositories(id) ON DELETE CASCADE;

--
-- Name: source_export_targets source_export_targets_sync_mode_set_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_export_targets
    ADD CONSTRAINT source_export_targets_sync_mode_set_by_fkey FOREIGN KEY (sync_mode_set_by) REFERENCES public.users(id);

--
-- Name: source_merged_revisions source_merged_revisions_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_merged_revisions
    ADD CONSTRAINT source_merged_revisions_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id) ON DELETE CASCADE;

--
-- Name: source_release_scopes source_release_scopes_credentials_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_release_scopes
    ADD CONSTRAINT source_release_scopes_credentials_project_id_fkey FOREIGN KEY (credentials_project_id) REFERENCES public.projects(id);

--
-- Name: source_release_scopes source_release_scopes_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_release_scopes
    ADD CONSTRAINT source_release_scopes_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id) ON DELETE CASCADE;

--
-- Name: source_review_operations source_review_operations_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_review_operations
    ADD CONSTRAINT source_review_operations_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES public.users(id);

--
-- Name: source_review_operations source_review_operations_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_review_operations
    ADD CONSTRAINT source_review_operations_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id) ON DELETE CASCADE;

--
-- Name: source_submissions source_submissions_approved_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_submissions
    ADD CONSTRAINT source_submissions_approved_by_fkey FOREIGN KEY (approved_by) REFERENCES public.users(id);

--
-- Name: source_submissions source_submissions_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_submissions
    ADD CONSTRAINT source_submissions_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id) ON DELETE CASCADE;

--
-- Name: source_submissions source_submissions_rejected_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_submissions
    ADD CONSTRAINT source_submissions_rejected_by_fkey FOREIGN KEY (rejected_by) REFERENCES public.users(id) NOT VALID;

--
-- Name: source_submissions source_submissions_repository_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_submissions
    ADD CONSTRAINT source_submissions_repository_id_fkey FOREIGN KEY (repository_id) REFERENCES public.our_git_repositories(id);

--
-- Name: source_submissions source_submissions_requested_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_submissions
    ADD CONSTRAINT source_submissions_requested_by_fkey FOREIGN KEY (requested_by) REFERENCES public.users(id);

--
-- Name: source_submissions source_submissions_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source_submissions
    ADD CONSTRAINT source_submissions_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.resources(id) ON DELETE CASCADE;

--
-- Name: team_code_checkpoint_parts team_code_checkpoint_parts_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_code_checkpoint_parts
    ADD CONSTRAINT team_code_checkpoint_parts_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.team_delivery_environments(thread_id) ON DELETE CASCADE;

--
-- Name: team_code_checkpoints team_code_checkpoints_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_code_checkpoints
    ADD CONSTRAINT team_code_checkpoints_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.team_delivery_environments(thread_id) ON DELETE CASCADE;

--
-- Name: team_coding_attempts team_coding_attempts_member_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_coding_attempts
    ADD CONSTRAINT team_coding_attempts_member_id_fkey FOREIGN KEY (member_id) REFERENCES public.users(id);

--
-- Name: team_coding_attempts team_coding_attempts_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_coding_attempts
    ADD CONSTRAINT team_coding_attempts_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.team_delivery_environments(thread_id);

--
-- Name: team_coding_operations team_coding_operations_thread_id_attempt_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_coding_operations
    ADD CONSTRAINT team_coding_operations_thread_id_attempt_id_fkey FOREIGN KEY (thread_id, attempt_id) REFERENCES public.team_coding_attempts(thread_id, attempt_id);

--
-- Name: team_coding_turns team_coding_turns_thread_id_attempt_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_coding_turns
    ADD CONSTRAINT team_coding_turns_thread_id_attempt_id_fkey FOREIGN KEY (thread_id, attempt_id) REFERENCES public.team_coding_attempts(thread_id, attempt_id) ON DELETE CASCADE;

--
-- Name: team_delegations team_delegations_conversation_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_delegations
    ADD CONSTRAINT team_delegations_conversation_id_fkey FOREIGN KEY (conversation_id) REFERENCES public.agent_conversations(id);

--
-- Name: team_delegations team_delegations_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_delegations
    ADD CONSTRAINT team_delegations_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.team_work(thread_id);

--
-- Name: team_deliveries team_deliveries_origin_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_deliveries
    ADD CONSTRAINT team_deliveries_origin_actor_id_fkey FOREIGN KEY (origin_actor_id) REFERENCES public.users(id);

--
-- Name: team_deliveries team_deliveries_origin_grant_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_deliveries
    ADD CONSTRAINT team_deliveries_origin_grant_id_fkey FOREIGN KEY (origin_grant_id) REFERENCES public.agent_connections(id);

--
-- Name: team_deliveries team_deliveries_question_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_deliveries
    ADD CONSTRAINT team_deliveries_question_id_fkey FOREIGN KEY (question_id) REFERENCES public.team_questions(id);

--
-- Name: team_deliveries team_deliveries_recovery_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_deliveries
    ADD CONSTRAINT team_deliveries_recovery_fkey FOREIGN KEY (thread_id, recovery_generation) REFERENCES public.team_delivery_recoveries(thread_id, generation) NOT VALID;

--
-- Name: team_deliveries team_deliveries_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_deliveries
    ADD CONSTRAINT team_deliveries_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.team_work(thread_id);

--
-- Name: team_delivery_bindings team_delivery_bindings_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_delivery_bindings
    ADD CONSTRAINT team_delivery_bindings_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.team_delivery_environments(thread_id);

--
-- Name: team_delivery_environments team_delivery_environments_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_delivery_environments
    ADD CONSTRAINT team_delivery_environments_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.team_work(thread_id);

--
-- Name: team_delivery_recoveries team_delivery_recoveries_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_delivery_recoveries
    ADD CONSTRAINT team_delivery_recoveries_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.team_delivery_environments(thread_id) ON DELETE CASCADE;

--
-- Name: team_delivery_retries team_delivery_retries_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_delivery_retries
    ADD CONSTRAINT team_delivery_retries_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES public.users(id);

--
-- Name: team_delivery_retries team_delivery_retries_delivery_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_delivery_retries
    ADD CONSTRAINT team_delivery_retries_delivery_id_fkey FOREIGN KEY (delivery_id) REFERENCES public.team_deliveries(id);

--
-- Name: team_delivery_retries team_delivery_retries_grant_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_delivery_retries
    ADD CONSTRAINT team_delivery_retries_grant_id_fkey FOREIGN KEY (grant_id) REFERENCES public.agent_connections(id);

--
-- Name: team_delivery_retries team_delivery_retries_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_delivery_retries
    ADD CONSTRAINT team_delivery_retries_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.team_work(thread_id);

--
-- Name: team_delivery_suspensions team_delivery_suspensions_binding_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_delivery_suspensions
    ADD CONSTRAINT team_delivery_suspensions_binding_id_fkey FOREIGN KEY (binding_id) REFERENCES public.team_delivery_bindings(id);

--
-- Name: team_delivery_suspensions team_delivery_suspensions_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_delivery_suspensions
    ADD CONSTRAINT team_delivery_suspensions_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.team_delivery_environments(thread_id);

--
-- Name: team_message_recipients team_message_recipients_acknowledged_connection_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_message_recipients
    ADD CONSTRAINT team_message_recipients_acknowledged_connection_fkey FOREIGN KEY (acknowledged_connection) REFERENCES public.agent_connections(id) ON DELETE SET NULL NOT VALID;

--
-- Name: team_message_recipients team_message_recipients_message_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_message_recipients
    ADD CONSTRAINT team_message_recipients_message_id_fkey FOREIGN KEY (message_id) REFERENCES public.team_messages(id) ON DELETE CASCADE;

--
-- Name: team_message_recipients team_message_recipients_recipient_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_message_recipients
    ADD CONSTRAINT team_message_recipients_recipient_id_fkey FOREIGN KEY (recipient_id) REFERENCES public.users(id) ON DELETE CASCADE;

--
-- Name: team_messages team_messages_org_id_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_messages
    ADD CONSTRAINT team_messages_org_id_project_id_fkey FOREIGN KEY (org_id, project_id) REFERENCES public.projects(org_id, id) ON DELETE CASCADE;

--
-- Name: team_messages team_messages_reply_to_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_messages
    ADD CONSTRAINT team_messages_reply_to_fkey FOREIGN KEY (reply_to) REFERENCES public.team_messages(id) ON DELETE SET NULL;

--
-- Name: team_messages team_messages_sender_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_messages
    ADD CONSTRAINT team_messages_sender_id_fkey FOREIGN KEY (sender_id) REFERENCES public.users(id) ON DELETE CASCADE;

--
-- Name: team_questions team_questions_answered_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_questions
    ADD CONSTRAINT team_questions_answered_by_fkey FOREIGN KEY (answered_by) REFERENCES public.users(id);

--
-- Name: team_questions team_questions_respondent_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_questions
    ADD CONSTRAINT team_questions_respondent_id_fkey FOREIGN KEY (respondent_id) REFERENCES public.users(id);

--
-- Name: team_questions team_questions_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_questions
    ADD CONSTRAINT team_questions_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.team_work(thread_id);

--
-- Name: team_validation_runs team_validation_runs_member_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_validation_runs
    ADD CONSTRAINT team_validation_runs_member_id_fkey FOREIGN KEY (member_id) REFERENCES public.users(id);

--
-- Name: team_validation_runs team_validation_runs_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_validation_runs
    ADD CONSTRAINT team_validation_runs_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.team_delivery_environments(thread_id);

--
-- Name: team_work team_work_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_work
    ADD CONSTRAINT team_work_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES public.users(id);

--
-- Name: team_work team_work_agent_principal_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_work
    ADD CONSTRAINT team_work_agent_principal_fkey FOREIGN KEY (agent_principal_id) REFERENCES public.agent_principals(id) NOT VALID;

--
-- Name: team_work team_work_conversation_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_work
    ADD CONSTRAINT team_work_conversation_id_fkey FOREIGN KEY (conversation_id) REFERENCES public.agent_conversations(id);

--
-- Name: team_work team_work_grant_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_work
    ADD CONSTRAINT team_work_grant_id_fkey FOREIGN KEY (grant_id) REFERENCES public.agent_connections(id);

--
-- Name: team_work team_work_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_work
    ADD CONSTRAINT team_work_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: team_work team_work_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_work
    ADD CONSTRAINT team_work_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.resources(id);

--
-- Name: team_work team_work_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_work
    ADD CONSTRAINT team_work_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.workspace_threads(id);

--
-- Name: team_workspace_bindings team_workspace_bindings_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_workspace_bindings
    ADD CONSTRAINT team_workspace_bindings_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.team_workspaces(project_id);

--
-- Name: team_workspaces team_workspaces_agent_principal_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_workspaces
    ADD CONSTRAINT team_workspaces_agent_principal_fkey FOREIGN KEY (agent_principal_id) REFERENCES public.agent_principals(id) NOT VALID;

--
-- Name: team_workspaces team_workspaces_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_workspaces
    ADD CONSTRAINT team_workspaces_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: team_workspaces team_workspaces_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.team_workspaces
    ADD CONSTRAINT team_workspaces_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id);

--
-- Name: telemetry_alert_deliveries telemetry_alert_deliveries_alert_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.telemetry_alert_deliveries
    ADD CONSTRAINT telemetry_alert_deliveries_alert_id_fkey FOREIGN KEY (alert_id) REFERENCES public.telemetry_alerts(id) ON DELETE CASCADE;

--
-- Name: telemetry_alerts telemetry_alerts_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.telemetry_alerts
    ADD CONSTRAINT telemetry_alerts_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES public.users(id);

--
-- Name: telemetry_alerts telemetry_alerts_agent_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.telemetry_alerts
    ADD CONSTRAINT telemetry_alerts_agent_id_fkey FOREIGN KEY (agent_id) REFERENCES public.agent_connections(id);

--
-- Name: telemetry_alerts telemetry_alerts_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.telemetry_alerts
    ADD CONSTRAINT telemetry_alerts_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: telemetry_alerts telemetry_alerts_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.telemetry_alerts
    ADD CONSTRAINT telemetry_alerts_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id);

--
-- Name: thread_activity thread_activity_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_activity
    ADD CONSTRAINT thread_activity_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES public.users(id) ON DELETE SET NULL;

--
-- Name: thread_activity thread_activity_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_activity
    ADD CONSTRAINT thread_activity_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.resources(id) ON DELETE CASCADE;

--
-- Name: thread_branch_heads thread_branch_heads_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_branch_heads
    ADD CONSTRAINT thread_branch_heads_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.resources(id) ON DELETE CASCADE;

--
-- Name: thread_closeouts thread_closeouts_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_closeouts
    ADD CONSTRAINT thread_closeouts_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.resources(id) ON DELETE CASCADE;

--
-- Name: thread_closures thread_closures_replaced_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_closures
    ADD CONSTRAINT thread_closures_replaced_by_fkey FOREIGN KEY (replaced_by) REFERENCES public.resources(id) ON DELETE SET NULL;

--
-- Name: thread_closures thread_closures_set_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_closures
    ADD CONSTRAINT thread_closures_set_by_fkey FOREIGN KEY (set_by) REFERENCES public.users(id) ON DELETE SET NULL;

--
-- Name: thread_closures thread_closures_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_closures
    ADD CONSTRAINT thread_closures_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.resources(id) ON DELETE CASCADE;

--
-- Name: thread_external_changes thread_external_changes_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_external_changes
    ADD CONSTRAINT thread_external_changes_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id) ON DELETE CASCADE;

--
-- Name: thread_external_changes thread_external_changes_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_external_changes
    ADD CONSTRAINT thread_external_changes_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.resources(id) ON DELETE CASCADE;

--
-- Name: thread_idle_notices thread_idle_notices_recipient_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_idle_notices
    ADD CONSTRAINT thread_idle_notices_recipient_id_fkey FOREIGN KEY (recipient_id) REFERENCES public.users(id) ON DELETE CASCADE;

--
-- Name: thread_idle_notices thread_idle_notices_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_idle_notices
    ADD CONSTRAINT thread_idle_notices_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.resources(id) ON DELETE CASCADE;

--
-- Name: thread_knowledge_fetches thread_knowledge_fetches_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_knowledge_fetches
    ADD CONSTRAINT thread_knowledge_fetches_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.team_work(thread_id) ON DELETE CASCADE;

--
-- Name: thread_lesson_triggers thread_lesson_triggers_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_lesson_triggers
    ADD CONSTRAINT thread_lesson_triggers_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.workspace_threads(id) ON DELETE CASCADE;

--
-- Name: thread_lesson_uses thread_lesson_uses_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_lesson_uses
    ADD CONSTRAINT thread_lesson_uses_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.workspace_threads(id) ON DELETE CASCADE;

--
-- Name: thread_nudges thread_nudges_recipient_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_nudges
    ADD CONSTRAINT thread_nudges_recipient_id_fkey FOREIGN KEY (recipient_id) REFERENCES public.users(id) ON DELETE CASCADE;

--
-- Name: thread_nudges thread_nudges_sender_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_nudges
    ADD CONSTRAINT thread_nudges_sender_id_fkey FOREIGN KEY (sender_id) REFERENCES public.users(id) ON DELETE CASCADE;

--
-- Name: thread_nudges thread_nudges_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_nudges
    ADD CONSTRAINT thread_nudges_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.resources(id) ON DELETE CASCADE;

--
-- Name: thread_source_bindings thread_source_bindings_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_source_bindings
    ADD CONSTRAINT thread_source_bindings_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id) ON DELETE CASCADE;

--
-- Name: thread_source_bindings thread_source_bindings_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_source_bindings
    ADD CONSTRAINT thread_source_bindings_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.resources(id) ON DELETE CASCADE;

--
-- Name: thread_status_overrides thread_status_overrides_set_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_status_overrides
    ADD CONSTRAINT thread_status_overrides_set_by_fkey FOREIGN KEY (set_by) REFERENCES public.users(id) ON DELETE CASCADE;

--
-- Name: thread_status_overrides thread_status_overrides_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_status_overrides
    ADD CONSTRAINT thread_status_overrides_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.resources(id) ON DELETE CASCADE;

--
-- Name: thread_subscriptions thread_subscriptions_member_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_subscriptions
    ADD CONSTRAINT thread_subscriptions_member_id_fkey FOREIGN KEY (member_id) REFERENCES public.users(id) ON DELETE CASCADE;

--
-- Name: thread_subscriptions thread_subscriptions_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.thread_subscriptions
    ADD CONSTRAINT thread_subscriptions_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.resources(id) ON DELETE CASCADE;

--
-- Name: vocabulary_changes vocabulary_changes_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.vocabulary_changes
    ADD CONSTRAINT vocabulary_changes_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES public.users(id);

--
-- Name: vocabulary_changes vocabulary_changes_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.vocabulary_changes
    ADD CONSTRAINT vocabulary_changes_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: vocabulary_changes vocabulary_changes_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.vocabulary_changes
    ADD CONSTRAINT vocabulary_changes_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id) ON DELETE CASCADE;

--
-- Name: vocabulary_changes vocabulary_changes_undone_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.vocabulary_changes
    ADD CONSTRAINT vocabulary_changes_undone_by_fkey FOREIGN KEY (undone_by) REFERENCES public.users(id);

--
-- Name: vocabulary_evidence vocabulary_evidence_author_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.vocabulary_evidence
    ADD CONSTRAINT vocabulary_evidence_author_id_fkey FOREIGN KEY (author_id) REFERENCES public.users(id);

--
-- Name: vocabulary_evidence vocabulary_evidence_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.vocabulary_evidence
    ADD CONSTRAINT vocabulary_evidence_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: vocabulary_evidence vocabulary_evidence_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.vocabulary_evidence
    ADD CONSTRAINT vocabulary_evidence_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id) ON DELETE CASCADE;

--
-- Name: vocabulary_inventories vocabulary_inventories_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.vocabulary_inventories
    ADD CONSTRAINT vocabulary_inventories_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id) ON DELETE CASCADE;

--
-- Name: vocabulary_runs vocabulary_runs_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.vocabulary_runs
    ADD CONSTRAINT vocabulary_runs_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES public.users(id);

--
-- Name: vocabulary_runs vocabulary_runs_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.vocabulary_runs
    ADD CONSTRAINT vocabulary_runs_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: vocabulary_runs vocabulary_runs_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.vocabulary_runs
    ADD CONSTRAINT vocabulary_runs_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id) ON DELETE CASCADE;

--
-- Name: vocabulary_settings vocabulary_settings_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.vocabulary_settings
    ADD CONSTRAINT vocabulary_settings_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: vocabulary_settings vocabulary_settings_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.vocabulary_settings
    ADD CONSTRAINT vocabulary_settings_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id) ON DELETE CASCADE;

--
-- Name: vocabulary_settings vocabulary_settings_updated_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.vocabulary_settings
    ADD CONSTRAINT vocabulary_settings_updated_by_fkey FOREIGN KEY (updated_by) REFERENCES public.users(id);

--
-- Name: vocabulary_suppressions vocabulary_suppressions_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.vocabulary_suppressions
    ADD CONSTRAINT vocabulary_suppressions_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES public.users(id);

--
-- Name: vocabulary_suppressions vocabulary_suppressions_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.vocabulary_suppressions
    ADD CONSTRAINT vocabulary_suppressions_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: vocabulary_suppressions vocabulary_suppressions_project_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.vocabulary_suppressions
    ADD CONSTRAINT vocabulary_suppressions_project_id_fkey FOREIGN KEY (project_id) REFERENCES public.projects(id) ON DELETE CASCADE;

--
-- Name: web_research_urls web_research_urls_conversation_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.web_research_urls
    ADD CONSTRAINT web_research_urls_conversation_id_fkey FOREIGN KEY (conversation_id) REFERENCES public.agent_conversations(id) ON DELETE CASCADE;

--
-- Name: web_research_usage web_research_usage_conversation_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.web_research_usage
    ADD CONSTRAINT web_research_usage_conversation_id_fkey FOREIGN KEY (conversation_id) REFERENCES public.agent_conversations(id) ON DELETE CASCADE;

--
-- Name: workspace_artifacts workspace_artifacts_document_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.workspace_artifacts
    ADD CONSTRAINT workspace_artifacts_document_id_fkey FOREIGN KEY (document_id) REFERENCES public.resources(id);

--
-- Name: workspace_artifacts workspace_artifacts_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.workspace_artifacts
    ADD CONSTRAINT workspace_artifacts_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.workspace_threads(id);

--
-- Name: workspace_attachments workspace_attachments_message_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.workspace_attachments
    ADD CONSTRAINT workspace_attachments_message_id_fkey FOREIGN KEY (message_id) REFERENCES public.workspace_messages(id);

--
-- Name: workspace_attachments workspace_attachments_org_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.workspace_attachments
    ADD CONSTRAINT workspace_attachments_org_id_fkey FOREIGN KEY (org_id) REFERENCES public.organizations(id);

--
-- Name: workspace_attachments workspace_attachments_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.workspace_attachments
    ADD CONSTRAINT workspace_attachments_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.workspace_threads(id);

--
-- Name: workspace_attachments workspace_attachments_uploader_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.workspace_attachments
    ADD CONSTRAINT workspace_attachments_uploader_id_fkey FOREIGN KEY (uploader_id) REFERENCES public.users(id);

--
-- Name: workspace_discussions workspace_discussions_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.workspace_discussions
    ADD CONSTRAINT workspace_discussions_id_fkey FOREIGN KEY (id) REFERENCES public.resources(id);

--
-- Name: workspace_discussions workspace_discussions_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.workspace_discussions
    ADD CONSTRAINT workspace_discussions_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.workspace_threads(id);

--
-- Name: workspace_links workspace_links_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.workspace_links
    ADD CONSTRAINT workspace_links_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.workspace_threads(id);

--
-- Name: workspace_messages workspace_messages_author_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.workspace_messages
    ADD CONSTRAINT workspace_messages_author_id_fkey FOREIGN KEY (author_id) REFERENCES public.users(id);

--
-- Name: workspace_messages workspace_messages_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.workspace_messages
    ADD CONSTRAINT workspace_messages_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.workspace_threads(id);

--
-- Name: workspace_pins workspace_pins_resource_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.workspace_pins
    ADD CONSTRAINT workspace_pins_resource_id_fkey FOREIGN KEY (resource_id) REFERENCES public.resources(id);

--
-- Name: workspace_pins workspace_pins_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.workspace_pins
    ADD CONSTRAINT workspace_pins_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.workspace_threads(id);

--
-- Name: workspace_pins workspace_pins_user_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.workspace_pins
    ADD CONSTRAINT workspace_pins_user_id_fkey FOREIGN KEY (user_id) REFERENCES public.users(id);

--
-- Name: workspace_questions workspace_questions_assignee_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.workspace_questions
    ADD CONSTRAINT workspace_questions_assignee_id_fkey FOREIGN KEY (assignee_id) REFERENCES public.users(id);

--
-- Name: workspace_questions workspace_questions_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.workspace_questions
    ADD CONSTRAINT workspace_questions_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.workspace_threads(id);

--
-- Name: workspace_reviews workspace_reviews_document_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.workspace_reviews
    ADD CONSTRAINT workspace_reviews_document_id_fkey FOREIGN KEY (document_id) REFERENCES public.resources(id);

--
-- Name: workspace_reviews workspace_reviews_requested_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.workspace_reviews
    ADD CONSTRAINT workspace_reviews_requested_by_fkey FOREIGN KEY (requested_by) REFERENCES public.users(id);

--
-- Name: workspace_reviews workspace_reviews_reviewer_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.workspace_reviews
    ADD CONSTRAINT workspace_reviews_reviewer_id_fkey FOREIGN KEY (reviewer_id) REFERENCES public.users(id);

--
-- Name: workspace_reviews workspace_reviews_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.workspace_reviews
    ADD CONSTRAINT workspace_reviews_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.workspace_threads(id);

--
-- Name: workspace_thread_members workspace_thread_members_thread_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.workspace_thread_members
    ADD CONSTRAINT workspace_thread_members_thread_id_fkey FOREIGN KEY (thread_id) REFERENCES public.workspace_threads(id);

--
-- Name: workspace_thread_members workspace_thread_members_user_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.workspace_thread_members
    ADD CONSTRAINT workspace_thread_members_user_id_fkey FOREIGN KEY (user_id) REFERENCES public.users(id);

--
-- Name: workspace_threads workspace_threads_follows_from_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.workspace_threads
    ADD CONSTRAINT workspace_threads_follows_from_fkey FOREIGN KEY (follows_from) REFERENCES public.resources(id) ON DELETE SET NULL;

--
-- Name: workspace_threads workspace_threads_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.workspace_threads
    ADD CONSTRAINT workspace_threads_id_fkey FOREIGN KEY (id) REFERENCES public.resources(id);

--
-- PostgreSQL database dump complete
--
