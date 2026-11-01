-- Original local authorization history.
ALTER TABLE resources ADD CONSTRAINT resources_registered_kind CHECK(kind IN ('organization','business_unit','project','thread','document','conversation','attachment','run','preview','release','finding'));
CREATE TABLE authz_roles (
 id UUID PRIMARY KEY, org_id UUID NOT NULL REFERENCES organizations(id), name TEXT NOT NULL,
 actions TEXT[] NOT NULL CHECK(cardinality(actions)>0 AND actions <@ ARRAY['read','create','comment','edit','review','approve','execute','release','manage_access','manage_org','delegate']::TEXT[]), builtin BOOLEAN NOT NULL DEFAULT FALSE,
 UNIQUE(org_id,name), UNIQUE(org_id,id)
);
CREATE TABLE authz_groups (
 id UUID PRIMARY KEY, org_id UUID NOT NULL REFERENCES organizations(id), name TEXT NOT NULL,
 UNIQUE(org_id,id), UNIQUE(org_id,name)
);
CREATE TABLE authz_group_members (
 org_id UUID NOT NULL, group_id UUID NOT NULL, user_id UUID NOT NULL,
 PRIMARY KEY(org_id,group_id,user_id),
 FOREIGN KEY(org_id,group_id) REFERENCES authz_groups(org_id,id) ON DELETE CASCADE,
 FOREIGN KEY(org_id,user_id) REFERENCES memberships(org_id,user_id)
);
CREATE INDEX authz_group_members_user ON authz_group_members(org_id,user_id,group_id);
CREATE TABLE authz_grants (
 id UUID PRIMARY KEY, org_id UUID NOT NULL REFERENCES organizations(id), resource_id UUID NOT NULL,
 subject_type TEXT NOT NULL CHECK(subject_type IN ('user','group')), subject_id UUID NOT NULL,
 role_id UUID NOT NULL, effect TEXT NOT NULL CHECK(effect IN ('allow','deny')),
 delegable BOOLEAN NOT NULL DEFAULT FALSE, source TEXT NOT NULL DEFAULT 'explicit',
 expires_at TIMESTAMPTZ,
 FOREIGN KEY(org_id,resource_id) REFERENCES resources(org_id,id) ON DELETE CASCADE,
 FOREIGN KEY(org_id,role_id) REFERENCES authz_roles(org_id,id),
 UNIQUE(org_id,resource_id,subject_type,subject_id,role_id,effect,source)
);
CREATE INDEX authz_grants_lookup ON authz_grants(org_id,subject_type,subject_id,resource_id);
CREATE INDEX authz_grants_resource ON authz_grants(org_id,resource_id);
CREATE TABLE authz_invalidation_outbox (
 id BIGSERIAL PRIMARY KEY, org_id UUID NOT NULL REFERENCES organizations(id), revision BIGINT NOT NULL,
 created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE OR REPLACE FUNCTION studio_security_parent_guard() RETURNS trigger LANGUAGE plpgsql AS $$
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
CREATE TRIGGER resources_security_parent_guard BEFORE INSERT OR UPDATE OF parent_id ON resources FOR EACH ROW EXECUTE FUNCTION studio_security_parent_guard();
CREATE TRIGGER business_units_security_parent_guard BEFORE INSERT OR UPDATE OF parent_id ON business_units FOR EACH ROW EXECUTE FUNCTION studio_security_parent_guard();
