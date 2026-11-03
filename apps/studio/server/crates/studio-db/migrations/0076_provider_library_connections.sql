CREATE TABLE provider_connections (
 id UUID PRIMARY KEY,
 tenant_id TEXT NOT NULL,
 library_id TEXT NOT NULL,
 method TEXT NOT NULL,
 slot TEXT NOT NULL,
 scope TEXT NOT NULL CHECK(scope IN ('personal','instance','organization')),
 owner_user_id UUID REFERENCES users(id),
 org_id UUID REFERENCES organizations(id),
 created_by UUID REFERENCES users(id),
 label TEXT NOT NULL CHECK(length(label) BETWEEN 1 AND 120),
 provider_name TEXT NOT NULL,
 profile_name TEXT NOT NULL,
 public_config JSONB NOT NULL DEFAULT '{}',
 state TEXT NOT NULL DEFAULT 'pending' CHECK(state IN ('pending','active','error','revoking','revoked')),
 selected BOOLEAN NOT NULL DEFAULT false,
 revision BIGINT NOT NULL DEFAULT 1,
 legacy_kind TEXT,
 created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 UNIQUE(tenant_id,provider_name),
 CHECK((scope='personal' AND owner_user_id IS NOT NULL AND org_id IS NULL) OR
       (scope='instance' AND owner_user_id IS NULL AND org_id IS NULL) OR
       (scope='organization' AND owner_user_id IS NULL AND org_id IS NOT NULL)),
 CHECK(NOT selected OR state='active')
);
CREATE UNIQUE INDEX provider_personal_default ON provider_connections(tenant_id,owner_user_id,slot) WHERE selected AND scope='personal';
CREATE UNIQUE INDEX provider_instance_default ON provider_connections(tenant_id,slot) WHERE selected AND scope='instance';
CREATE UNIQUE INDEX provider_organization_default ON provider_connections(tenant_id,org_id,slot) WHERE selected AND scope='organization';

-- Preserve existing organization authority. A later explicit reconnect may choose
-- personal or instance scope; this migration never broadens a credential's access.
INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,state,selected,revision,legacy_kind,created_at,updated_at)
 SELECT id,tenant_id,CASE provider WHEN 'openrouter.chat' THEN 'openrouter' ELSE 'tuara' END,
 'api-key',CASE provider WHEN 'openrouter.chat' THEN 'openrouter' ELSE 'tuara' END,
 'organization',org_id,authorized_by,label,
 CASE provider WHEN 'openrouter.chat' THEN 'openrouter-' ELSE 'tuara-' END || replace(id::text,'-',''),
 CASE provider WHEN 'openrouter.chat' THEN 'openrouter' ELSE 'tuara' END,
 state,is_default,revision,'model',created_at,updated_at
 FROM model_connections WHERE provider IN ('openrouter.chat','tuara.chat');

ALTER TABLE team_delivery_environments ADD COLUMN provider_revision BIGINT NOT NULL DEFAULT 1;
ALTER TABLE team_delivery_environments ADD COLUMN applied_provider_revision BIGINT NOT NULL DEFAULT 0;
ALTER TABLE team_workspaces ADD COLUMN provider_revision BIGINT NOT NULL DEFAULT 1;
ALTER TABLE team_workspaces ADD COLUMN applied_provider_revision BIGINT NOT NULL DEFAULT 0;
ALTER TABLE team_coding_attempts DROP CONSTRAINT team_coding_attempts_harness_check;
ALTER TABLE team_coding_attempts ADD CONSTRAINT team_coding_attempts_harness_check CHECK(harness IN ('claude','codex','cursor')) NOT VALID;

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
 CHECK ((scope='personal' AND owner_user_id IS NOT NULL) OR (scope='instance' AND owner_user_id IS NULL)),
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
