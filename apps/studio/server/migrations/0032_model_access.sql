-- Opaque call permits are hash-only; provider targets remain broker-owned.
ALTER TABLE intelligence_model_calls ADD COLUMN hosted_broker BOOLEAN NOT NULL DEFAULT false;
CREATE TABLE model_connections (
 id UUID PRIMARY KEY,
 org_id UUID NOT NULL REFERENCES organizations(id),
 tenant_id TEXT NOT NULL CHECK(length(tenant_id) BETWEEN 1 AND 128),
 provider TEXT NOT NULL CHECK(provider IN('openai.responses','anthropic.messages')),
 ownership TEXT NOT NULL CHECK(ownership IN('platform','customer')),
 label TEXT NOT NULL CHECK(length(label) BETWEEN 1 AND 120),
 revision BIGINT NOT NULL DEFAULT 1 CHECK(revision>0),
 state TEXT NOT NULL DEFAULT 'pending' CHECK(state IN('pending','active','revoked')),
 enrollment_id TEXT,
 google_subject TEXT,
 exchange_verified_at TIMESTAMPTZ,
 inference_verified_at TIMESTAMPTZ,
 is_default BOOLEAN NOT NULL DEFAULT false,
 authorized_by UUID REFERENCES users(id),
 created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 UNIQUE(org_id,id),
 CHECK(NOT is_default OR state='active'),
 CHECK(state<>'active' OR (enrollment_id IS NOT NULL AND google_subject IS NOT NULL AND exchange_verified_at IS NOT NULL AND inference_verified_at IS NOT NULL))
);
CREATE UNIQUE INDEX model_connection_default ON model_connections(org_id,provider) WHERE is_default;
-- A customer identity cannot be reused across organizations or platform billing.
CREATE UNIQUE INDEX model_customer_subject ON model_connections(org_id,google_subject,provider) WHERE ownership='customer' AND state='active';
CREATE TABLE model_interactive_budgets (
 id UUID PRIMARY KEY,
 org_id UUID NOT NULL REFERENCES organizations(id),
 conversation_id UUID NOT NULL REFERENCES agent_conversations(id),
 max_calls INTEGER NOT NULL CHECK(max_calls BETWEEN 1 AND 100),
 max_input_bytes BIGINT NOT NULL CHECK(max_input_bytes BETWEEN 1024 AND 67108864),
 max_output_bytes BIGINT NOT NULL CHECK(max_output_bytes BETWEEN 1024 AND 16777216),
 max_output_tokens BIGINT NOT NULL CHECK(max_output_tokens BETWEEN 1 AND 65536),
 deadline TIMESTAMPTZ NOT NULL,
 created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 UNIQUE(org_id,conversation_id)
);
CREATE TABLE model_aggregate_budgets (
 id UUID PRIMARY KEY,
 tenant_id TEXT NOT NULL,
 org_id UUID NOT NULL REFERENCES organizations(id),
 window_start TIMESTAMPTZ NOT NULL,
 deadline TIMESTAMPTZ NOT NULL,
 max_calls BIGINT NOT NULL CHECK(max_calls BETWEEN 1 AND 10000),
 max_input_bytes BIGINT NOT NULL CHECK(max_input_bytes BETWEEN 1024 AND 1073741824),
 max_output_bytes BIGINT NOT NULL CHECK(max_output_bytes BETWEEN 1024 AND 268435456),
 UNIQUE(tenant_id,window_start)
);
CREATE TABLE model_call_permits (
 aggregate_budget_id UUID NOT NULL REFERENCES model_aggregate_budgets(id),
 call_id UUID PRIMARY KEY,
 tenant_id TEXT NOT NULL,
 org_id UUID NOT NULL REFERENCES organizations(id),
 actor_id UUID NOT NULL REFERENCES users(id),
 conversation_id UUID NOT NULL REFERENCES agent_conversations(id),
 session_id TEXT NOT NULL CHECK(length(session_id) BETWEEN 1 AND 256),
 scope JSONB NOT NULL,
 invocation_id UUID REFERENCES intelligence_invocations(id),
 interactive_budget_id UUID REFERENCES model_interactive_budgets(id),
 connection_id UUID NOT NULL,
 connection_revision BIGINT NOT NULL CHECK(connection_revision>0),
 provider TEXT NOT NULL CHECK(provider IN('openai.responses','anthropic.messages')),
 model_id TEXT NOT NULL CHECK(length(model_id) BETWEEN 1 AND 256),
 request_hash TEXT NOT NULL CHECK(length(request_hash)=64),
 permit_hash TEXT NOT NULL UNIQUE CHECK(length(permit_hash)=64),
 permit_expires_at TIMESTAMPTZ NOT NULL,
 deadline TIMESTAMPTZ NOT NULL,
 input_reserved BIGINT NOT NULL CHECK(input_reserved>0),
 output_reserved BIGINT NOT NULL CHECK(output_reserved>0),
 max_output_tokens BIGINT NOT NULL CHECK(max_output_tokens>0),
 wire_sha256 TEXT CHECK(length(wire_sha256)=64),
 wire_input_bytes BIGINT CHECK(wire_input_bytes>=0),
 lease_id UUID UNIQUE,
 claimed_at TIMESTAMPTZ,
 completion JSONB,
 created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 FOREIGN KEY(org_id,connection_id) REFERENCES model_connections(org_id,id),
 CHECK((invocation_id IS NULL)<>(interactive_budget_id IS NULL)),
 CHECK((lease_id IS NULL AND wire_sha256 IS NULL AND claimed_at IS NULL AND wire_input_bytes IS NULL) OR (lease_id IS NOT NULL AND wire_sha256 IS NOT NULL AND claimed_at IS NOT NULL AND wire_input_bytes IS NOT NULL))
);
CREATE INDEX model_permit_interactive_budget ON model_call_permits(interactive_budget_id);
CREATE FUNCTION preserve_hosted_budget() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 RAISE EXCEPTION 'Hosted interactive budgets are immutable';
END $$;
CREATE TRIGGER preserve_hosted_interactive_budget BEFORE UPDATE ON model_interactive_budgets FOR EACH ROW EXECUTE FUNCTION preserve_hosted_budget();

CREATE TRIGGER preserve_hosted_aggregate_budget BEFORE UPDATE ON model_aggregate_budgets FOR EACH ROW EXECUTE FUNCTION preserve_hosted_budget();
