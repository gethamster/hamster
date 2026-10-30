-- Organization credentials belong to Adam's App vault, never to a human user.
-- Existing personal bindings retain their original ownership and approval checks.
ALTER TABLE intelligence_outbound_connections
 ADD COLUMN ownership TEXT NOT NULL DEFAULT 'personal',
 ADD COLUMN organization_connection_id UUID,
 ALTER COLUMN owner_id DROP NOT NULL,
 ADD CONSTRAINT outbound_organization_identity UNIQUE(org_id,id);

CREATE TABLE intelligence_organization_outbound_connections (
 id UUID PRIMARY KEY,
 org_id UUID NOT NULL REFERENCES organizations(id),
 initial_binding_id UUID NOT NULL,
 provider_id TEXT NOT NULL CHECK(length(provider_id) BETWEEN 1 AND 64),
 provider JSONB NOT NULL CHECK(jsonb_typeof(provider)='object'),
 provider_hash TEXT NOT NULL CHECK(length(provider_hash)=64),
 source_id UUID NOT NULL,
 actor_ids UUID[] NOT NULL CHECK(cardinality(actor_ids) BETWEEN 1 AND 500 AND array_position(actor_ids,NULL) IS NULL),
 audience UUID[] NOT NULL CHECK(cardinality(audience) BETWEEN 1 AND 500 AND array_position(audience,NULL) IS NULL),
 policy_revision BIGINT NOT NULL,
 runtime_owner JSONB NOT NULL,
 requested_by UUID NOT NULL REFERENCES users(id),
 authorized_by UUID REFERENCES users(id),
 state TEXT NOT NULL DEFAULT 'pending' CHECK(state IN('pending','approved','denied','revoked')),
 expires_at TIMESTAMPTZ NOT NULL,
 created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 responded_at TIMESTAMPTZ,
 revoked_at TIMESTAMPTZ,
 UNIQUE(org_id,id),
 FOREIGN KEY(org_id,source_id) REFERENCES resources(org_id,id),
 FOREIGN KEY(org_id,initial_binding_id) REFERENCES intelligence_outbound_connections(org_id,id) DEFERRABLE INITIALLY DEFERRED,
 CHECK(requested_by=ANY(actor_ids)),
 CHECK((authorized_by IS NULL)=(responded_at IS NULL)),
 CHECK(state<>'pending' OR (authorized_by IS NULL AND responded_at IS NULL AND revoked_at IS NULL)),
 CHECK(expires_at>created_at),
 CHECK((state IN('approved','denied') AND authorized_by IS NOT NULL AND responded_at IS NOT NULL)
       OR state IN('pending','revoked')),
 CHECK(state<>'revoked' OR revoked_at IS NOT NULL),
 CONSTRAINT organization_outbound_runtime_shape CHECK ((
  jsonb_typeof(runtime_owner)='object'
  AND runtime_owner ?& ARRAY['runtimeUrl','applicationId','applicationRevision','tenantId','projectId']
  AND runtime_owner-ARRAY['runtimeUrl','applicationId','applicationRevision','tenantId','projectId']='{}'::jsonb
  AND jsonb_typeof(runtime_owner->'runtimeUrl')='string'
  AND length(runtime_owner->>'runtimeUrl') BETWEEN 1 AND 2048
  AND jsonb_typeof(runtime_owner->'applicationId')='string'
  AND length(runtime_owner->>'applicationId') BETWEEN 1 AND 128
  AND jsonb_typeof(runtime_owner->'applicationRevision')='string'
  AND length(runtime_owner->>'applicationRevision') BETWEEN 1 AND 512
  AND jsonb_typeof(runtime_owner->'tenantId')='string'
  AND length(runtime_owner->>'tenantId') BETWEEN 1 AND 256
  AND jsonb_typeof(runtime_owner->'projectId')='string'
  AND length(runtime_owner->>'projectId') BETWEEN 1 AND 256
 ) IS TRUE)
);

ALTER TABLE intelligence_outbound_connections
 ADD CONSTRAINT outbound_owner_kind CHECK (
  (ownership='personal' AND owner_id IS NOT NULL AND organization_connection_id IS NULL)
  OR (ownership='organization' AND owner_id IS NULL AND organization_connection_id IS NOT NULL)),
 ADD CONSTRAINT outbound_organization_connection FOREIGN KEY(org_id,organization_connection_id)
  REFERENCES intelligence_organization_outbound_connections(org_id,id) DEFERRABLE INITIALLY DEFERRED;

-- A subsequent organization read inherits an actual administrator grant, not a
-- fabricated per-read human response or native authorization event.
ALTER TABLE intelligence_outbound_connections
 DROP CONSTRAINT intelligence_outbound_connections_check2,
 DROP CONSTRAINT intelligence_outbound_connections_check3,
 ADD CONSTRAINT outbound_human_approval CHECK (
  state NOT IN('approved','denied') OR response_operation_id IS NOT NULL
  OR (ownership='organization' AND organization_connection_id IS NOT NULL)),
 ADD CONSTRAINT outbound_verified_receipt CHECK (
  verified_at IS NULL OR (last_content_digest IS NOT NULL AND
   (response_operation_id IS NOT NULL OR (ownership='organization' AND organization_connection_id IS NOT NULL))));

CREATE INDEX organization_outbound_provider ON intelligence_organization_outbound_connections(org_id,provider_id,state);
CREATE FUNCTION intelligence_organization_outbound_immutable() RETURNS trigger LANGUAGE plpgsql AS $$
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
CREATE TRIGGER intelligence_organization_outbound_immutable BEFORE UPDATE ON intelligence_organization_outbound_connections
 FOR EACH ROW EXECUTE FUNCTION intelligence_organization_outbound_immutable();
