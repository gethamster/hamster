-- Outbound personal access is distinct from inbound agent/MCP connection grants.
CREATE TABLE intelligence_outbound_connections (
 id UUID PRIMARY KEY,
 org_id UUID NOT NULL REFERENCES organizations(id),
 conversation_id UUID NOT NULL REFERENCES agent_conversations(id),
 session_id TEXT NOT NULL CHECK(length(session_id) BETWEEN 1 AND 256),
 owner_id UUID NOT NULL REFERENCES users(id),
 actor_id UUID NOT NULL REFERENCES users(id),
 target_id UUID NOT NULL,
 target_version BIGINT NOT NULL,
 execution_context JSONB NOT NULL CHECK(jsonb_typeof(execution_context)='object'),
 source_snapshot JSONB NOT NULL CHECK(jsonb_typeof(source_snapshot)='array'),
 provider_id TEXT NOT NULL CHECK(length(provider_id) BETWEEN 1 AND 64),
 provider JSONB NOT NULL CHECK(jsonb_typeof(provider)='object'),
 provider_hash TEXT NOT NULL CHECK(length(provider_hash)=64),
 operation_id TEXT NOT NULL CHECK(operation_id ~ '^[A-Za-z0-9:_.-]{1,128}$'),
 request_hash TEXT NOT NULL CHECK(length(request_hash)=64),
 invocation_id UUID REFERENCES intelligence_invocations(id),
 state TEXT NOT NULL DEFAULT 'pending' CHECK(state IN('pending','approved','denied','revoked')),
 attempt_id TEXT CHECK(length(attempt_id) BETWEEN 1 AND 256),
 authorization_url TEXT CHECK(length(authorization_url) BETWEEN 1 AND 4096),
 callback_url TEXT CHECK(length(callback_url) BETWEEN 1 AND 4096),
 decline_delivered_at TIMESTAMPTZ,
 callback_digest TEXT CHECK(length(callback_digest)=64),
 response_operation_id TEXT CHECK(response_operation_id ~ '^[A-Za-z0-9:_.-]{1,128}$'),
 native_event_id TEXT CHECK(length(native_event_id) BETWEEN 1 AND 256),
 responded_at TIMESTAMPTZ,
 verified_at TIMESTAMPTZ,
 last_content_digest TEXT CHECK(length(last_content_digest)=64),
 revoked_at TIMESTAMPTZ,
 created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 expires_at TIMESTAMPTZ NOT NULL DEFAULT now()+interval '1 hour',
 FOREIGN KEY(org_id,target_id) REFERENCES resources(org_id,id),
 UNIQUE(org_id,conversation_id,operation_id),
 CHECK((attempt_id IS NULL AND authorization_url IS NULL AND callback_digest IS NULL AND callback_url IS NULL) OR (attempt_id IS NOT NULL AND authorization_url IS NOT NULL AND callback_digest IS NOT NULL AND callback_url IS NOT NULL)),
 CHECK((response_operation_id IS NULL AND responded_at IS NULL AND native_event_id IS NULL) OR (response_operation_id IS NOT NULL AND responded_at IS NOT NULL AND native_event_id IS NOT NULL)),
 CHECK(state NOT IN('approved','denied') OR response_operation_id IS NOT NULL),
 CHECK(verified_at IS NULL OR response_operation_id IS NOT NULL AND last_content_digest IS NOT NULL),
 CHECK(state<>'revoked' OR revoked_at IS NOT NULL)
);
CREATE INDEX intelligence_outbound_owner ON intelligence_outbound_connections(org_id,owner_id,created_at DESC);
CREATE FUNCTION intelligence_outbound_immutable() RETURNS trigger LANGUAGE plpgsql AS $$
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
CREATE TRIGGER intelligence_outbound_immutable BEFORE UPDATE ON intelligence_outbound_connections
 FOR EACH ROW EXECUTE FUNCTION intelligence_outbound_immutable();
