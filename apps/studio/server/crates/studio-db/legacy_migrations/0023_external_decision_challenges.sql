-- Standalone external human challenges do not manufacture native invocations.
CREATE TABLE external_decision_challenges (
 id UUID PRIMARY KEY,
 org_id UUID NOT NULL REFERENCES organizations(id),
 project_id UUID NOT NULL,
 requester_actor_id UUID NOT NULL REFERENCES users(id),
 creation_operation_id TEXT NOT NULL CHECK(creation_operation_id ~ '^[A-Za-z0-9:_.-]{1,128}$'),
 thread_id UUID NOT NULL,
 expected_version BIGINT NOT NULL CHECK(expected_version >= 0),
 respondent_id UUID NOT NULL REFERENCES users(id),
 action TEXT NOT NULL CHECK(action IN ('review','accept','release')),
 payload JSONB NOT NULL CHECK(jsonb_typeof(payload)='object'),
 request_hash TEXT NOT NULL CHECK(length(request_hash)=64),
 normalized_request JSONB NOT NULL CHECK(jsonb_typeof(normalized_request)='object'),
 origin_grant_id UUID NOT NULL REFERENCES agent_connections(id),
 auth_revision BIGINT NOT NULL,
 source_versions JSONB NOT NULL CHECK(jsonb_typeof(source_versions)='array'),
 canonical_evidence JSONB NOT NULL CHECK(jsonb_typeof(canonical_evidence)='object'),
 expires_in_seconds INTEGER NOT NULL CHECK(expires_in_seconds BETWEEN 60 AND 3600),
 expires_at TIMESTAMPTZ NOT NULL,
 state TEXT NOT NULL DEFAULT 'pending' CHECK(state IN ('pending','approved','declined','admitted','completed','expired','rejected')),
 response_operation_id TEXT CHECK(response_operation_id ~ '^[A-Za-z0-9:_.-]{1,128}$'),
 human_decision TEXT CHECK(human_decision IN ('approve','decline')),
 responded_by UUID REFERENCES users(id),
 responded_at TIMESTAMPTZ,
 owning_operation_id TEXT CHECK(owning_operation_id ~ '^[A-Za-z0-9:_.-]{1,128}$'),
 owning_receipt JSONB CHECK(jsonb_typeof(owning_receipt)='object'),
 created_at TIMESTAMPTZ NOT NULL,
 FOREIGN KEY(org_id,project_id) REFERENCES projects(org_id,id),
 FOREIGN KEY(org_id,thread_id) REFERENCES resources(org_id,id),
 UNIQUE(org_id,project_id,requester_actor_id,creation_operation_id),
 CHECK(expires_at = created_at + expires_in_seconds * interval '1 second'),
 CHECK(state <> 'pending' OR (response_operation_id IS NULL AND human_decision IS NULL AND responded_by IS NULL AND responded_at IS NULL AND owning_operation_id IS NULL AND owning_receipt IS NULL)),
 CHECK(state NOT IN ('declined','expired') OR (owning_operation_id IS NULL AND owning_receipt IS NULL)),
 CHECK((response_operation_id IS NULL AND human_decision IS NULL AND responded_by IS NULL AND responded_at IS NULL)
    OR (response_operation_id IS NOT NULL AND human_decision IS NOT NULL AND responded_by IS NOT NULL AND responded_by = respondent_id AND responded_at IS NOT NULL)),
 CHECK(state NOT IN ('approved','admitted','completed') OR human_decision IS NOT NULL AND human_decision='approve'),
 CHECK(state <> 'declined' OR human_decision IS NOT NULL AND human_decision='decline'),
 CHECK(state NOT IN ('admitted','completed') OR owning_operation_id IS NOT NULL),
 CHECK(state <> 'completed' OR owning_receipt IS NOT NULL)
);
CREATE INDEX external_decision_challenges_respondent ON external_decision_challenges(org_id,respondent_id,state);
CREATE FUNCTION external_decision_challenge_immutable() RETURNS trigger LANGUAGE plpgsql AS $$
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
CREATE TRIGGER external_decision_challenge_immutable BEFORE INSERT OR UPDATE ON external_decision_challenges
 FOR EACH ROW EXECUTE FUNCTION external_decision_challenge_immutable();
