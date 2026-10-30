-- Native requests are observed from Adam's authenticated durable session stream.
-- Captured authority and schemas cannot be rewritten by a later presentation poll.
ALTER TABLE intelligence_decisions ADD COLUMN source_snapshot JSONB NOT NULL DEFAULT '[]'
 CHECK(jsonb_typeof(source_snapshot)='array');
CREATE FUNCTION intelligence_decision_immutable() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF (NEW.id,NEW.org_id,NEW.invocation_id,NEW.requester_id,NEW.respondent_id,NEW.kind,
     NEW.question,NEW.target_id,NEW.target_version,NEW.action,NEW.audience,
     NEW.action_operation_id,NEW.policy_revision,NEW.request_hash,NEW.operation_id,
     NEW.expires_at,NEW.source_snapshot,NEW.created_at)
 IS DISTINCT FROM
    (OLD.id,OLD.org_id,OLD.invocation_id,OLD.requester_id,OLD.respondent_id,OLD.kind,
     OLD.question,OLD.target_id,OLD.target_version,OLD.action,OLD.audience,
     OLD.action_operation_id,OLD.policy_revision,OLD.request_hash,OLD.operation_id,
     OLD.expires_at,OLD.source_snapshot,OLD.created_at) THEN
  RAISE EXCEPTION 'Decision authority and source snapshot are immutable';
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER intelligence_decision_immutable BEFORE UPDATE ON intelligence_decisions
 FOR EACH ROW EXECUTE FUNCTION intelligence_decision_immutable();
CREATE TABLE intelligence_native_inputs (
 id UUID PRIMARY KEY,
 org_id UUID NOT NULL REFERENCES organizations(id),
 conversation_id UUID NOT NULL REFERENCES agent_conversations(id),
 session_id TEXT NOT NULL CHECK(length(session_id) BETWEEN 1 AND 256),
 input_request_id TEXT NOT NULL CHECK(length(input_request_id) BETWEEN 1 AND 512),
 input_event_id TEXT NOT NULL CHECK(length(input_event_id) BETWEEN 1 AND 256),
 delivery_ids TEXT[] NOT NULL CHECK(cardinality(delivery_ids) BETWEEN 1 AND 100),
 respondent_id UUID NOT NULL REFERENCES users(id),
 target_id UUID NOT NULL,
 target_version BIGINT NOT NULL,
 audience UUID[] NOT NULL,
 policy_revision BIGINT NOT NULL,
 native_request JSONB NOT NULL CHECK(jsonb_typeof(native_request)='object'),
 source_snapshot JSONB NOT NULL CHECK(jsonb_typeof(source_snapshot)='array'),
 state TEXT NOT NULL DEFAULT 'pending' CHECK(state IN('pending','submitted','resolved')),
 reply_operation_id TEXT,
 reply_value JSONB,
 replied_by UUID REFERENCES users(id),
 replied_at TIMESTAMPTZ,
 created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 FOREIGN KEY(org_id,target_id) REFERENCES resources(org_id,id),
 UNIQUE(conversation_id,session_id,input_request_id),
 CHECK(native_request->>'requestId'=input_request_id)
);
CREATE INDEX intelligence_native_inputs_pending ON intelligence_native_inputs(org_id,conversation_id,state);
CREATE FUNCTION intelligence_native_input_immutable() RETURNS trigger LANGUAGE plpgsql AS $$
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
CREATE TRIGGER intelligence_native_input_immutable BEFORE UPDATE ON intelligence_native_inputs
 FOR EACH ROW EXECUTE FUNCTION intelligence_native_input_immutable();
