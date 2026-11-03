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
