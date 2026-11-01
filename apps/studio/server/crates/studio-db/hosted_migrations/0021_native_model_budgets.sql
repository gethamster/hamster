-- Explicit policy: legacy max_tokens promises remain strict; they are never silently reinterpreted.
ALTER TABLE intelligence_automation_grants
 ADD COLUMN budget_kind TEXT NOT NULL DEFAULT 'strict_tokens' CHECK(budget_kind IN('strict_tokens','bounded_calls')),
 ADD COLUMN max_model_calls INTEGER NOT NULL DEFAULT 8 CHECK(max_model_calls BETWEEN 1 AND 100),
 ADD COLUMN max_input_bytes BIGINT NOT NULL DEFAULT 262144 CHECK(max_input_bytes BETWEEN 1024 AND 1048576),
 ADD COLUMN max_output_bytes BIGINT NOT NULL DEFAULT 65536 CHECK(max_output_bytes BETWEEN 1024 AND 1048576);
ALTER TABLE intelligence_invocations
 ADD COLUMN budget_kind TEXT NOT NULL DEFAULT 'strict_tokens' CHECK(budget_kind IN('strict_tokens','bounded_calls')),
 ADD COLUMN max_model_calls INTEGER NOT NULL DEFAULT 8 CHECK(max_model_calls BETWEEN 1 AND 100),
 ADD COLUMN max_input_bytes BIGINT NOT NULL DEFAULT 262144 CHECK(max_input_bytes BETWEEN 1024 AND 1048576),
 ADD COLUMN max_output_bytes BIGINT NOT NULL DEFAULT 65536 CHECK(max_output_bytes BETWEEN 1024 AND 1048576);
CREATE TABLE intelligence_model_calls (
 id UUID PRIMARY KEY,
 invocation_id UUID NOT NULL REFERENCES intelligence_invocations(id),
 session_id TEXT NOT NULL CHECK(length(session_id) BETWEEN 1 AND 256),
 request_hash TEXT NOT NULL CHECK(length(request_hash)=64),
 provider TEXT NOT NULL CHECK(length(provider) BETWEEN 1 AND 128),
 model_id TEXT NOT NULL CHECK(length(model_id) BETWEEN 1 AND 256),
 input_bytes BIGINT NOT NULL CHECK(input_bytes>=0),
 input_reserved BIGINT NOT NULL CHECK(input_reserved>=0),
 output_reserved BIGINT NOT NULL CHECK(output_reserved>=0),
 state TEXT NOT NULL DEFAULT 'reserved' CHECK(state IN('reserved','settled')),
 input_actual BIGINT CHECK(input_actual>=0),
 output_actual BIGINT CHECK(output_actual>=0),
 created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 settled_at TIMESTAMPTZ,
 CHECK((state='reserved' AND input_actual IS NULL AND output_actual IS NULL) OR
       (state='settled' AND input_actual IS NOT NULL AND output_actual IS NOT NULL))
);
CREATE INDEX intelligence_model_calls_invocation ON intelligence_model_calls(invocation_id);
CREATE FUNCTION preserve_native_budget() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NEW.budget_kind<>OLD.budget_kind OR NEW.max_model_calls<>OLD.max_model_calls OR
    NEW.max_input_bytes<>OLD.max_input_bytes OR NEW.max_output_bytes<>OLD.max_output_bytes OR
    (to_jsonb(NEW)->'max_tokens') IS DISTINCT FROM (to_jsonb(OLD)->'max_tokens') OR
    (to_jsonb(NEW)->'deadline') IS DISTINCT FROM (to_jsonb(OLD)->'deadline') OR
    (to_jsonb(NEW)->'token_budget') IS DISTINCT FROM (to_jsonb(OLD)->'token_budget') OR
    (to_jsonb(NEW)->'expires_at') IS DISTINCT FROM (to_jsonb(OLD)->'expires_at') THEN
  RAISE EXCEPTION 'Native model budgets are immutable';
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER preserve_invocation_native_budget BEFORE UPDATE ON intelligence_invocations
 FOR EACH ROW EXECUTE FUNCTION preserve_native_budget();
CREATE TRIGGER preserve_grant_native_budget BEFORE UPDATE ON intelligence_automation_grants
 FOR EACH ROW EXECUTE FUNCTION preserve_native_budget();
