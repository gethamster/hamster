CREATE TABLE provider_model_defaults (
 id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
 tenant_id TEXT NOT NULL CHECK (length(tenant_id) BETWEEN 1 AND 128),
 scope TEXT NOT NULL CHECK (scope IN ('personal','instance')),
 owner_user_id UUID REFERENCES users(id),
 role TEXT NOT NULL CHECK (role IN ('system','discovery','delivery')),
 connection_id UUID NOT NULL REFERENCES provider_connections(id),
 model_id TEXT NOT NULL CHECK (length(model_id) BETWEEN 1 AND 256),
 updated_by UUID NOT NULL REFERENCES users(id),
 updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 CHECK ((scope='personal' AND owner_user_id IS NOT NULL AND role<>'system') OR (scope='instance' AND owner_user_id IS NULL)),
 UNIQUE NULLS NOT DISTINCT (tenant_id,scope,owner_user_id,role)
);

CREATE TABLE provider_model_calls (
 id UUID PRIMARY KEY,
 tenant_id TEXT NOT NULL,
 org_id UUID NOT NULL REFERENCES organizations(id),
 actor_id UUID NOT NULL REFERENCES users(id),
 conversation_id UUID NOT NULL REFERENCES agent_conversations(id),
 session_id TEXT NOT NULL CHECK (length(session_id) BETWEEN 1 AND 256),
 scope JSONB NOT NULL,
 connection_id UUID NOT NULL REFERENCES provider_connections(id),
 connection_revision BIGINT NOT NULL CHECK (connection_revision>0),
 budget_id UUID NOT NULL REFERENCES model_interactive_budgets(id),
 aggregate_budget_id UUID NOT NULL REFERENCES model_aggregate_budgets(id),
 provider TEXT NOT NULL,
 model_id TEXT NOT NULL,
 request_hash TEXT NOT NULL CHECK (length(request_hash)=64),
 input_bytes BIGINT NOT NULL CHECK (input_bytes>=0),
 output_reserved BIGINT NOT NULL CHECK (output_reserved>0),
 max_output_tokens BIGINT NOT NULL CHECK (max_output_tokens>0),
 receipt JSONB,
 created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX provider_model_calls_budget ON provider_model_calls(budget_id);
CREATE INDEX provider_model_calls_aggregate ON provider_model_calls(aggregate_budget_id);
