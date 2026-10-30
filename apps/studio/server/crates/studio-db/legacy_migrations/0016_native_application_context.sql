ALTER TABLE resources DROP CONSTRAINT resources_registered_kind;
ALTER TABLE resources ADD CONSTRAINT resources_registered_kind CHECK(kind IN ('organization','business_unit','project','thread','document','conversation','attachment','run','preview','release','finding','knowledge','goal','initiative','measure','memory'));
ALTER TABLE agent_conversations ALTER COLUMN project_id DROP NOT NULL;
-- Preserve the old execution owner for every existing conversation.
ALTER TABLE agent_conversations ADD COLUMN application_id TEXT NOT NULL DEFAULT 'branch-agent';
ALTER TABLE agent_conversations ADD COLUMN runtime_url TEXT;
ALTER TABLE agent_conversations ADD COLUMN application_revision TEXT;
ALTER TABLE agent_conversations ADD COLUMN execution_tenant TEXT;
ALTER TABLE agent_conversations ADD COLUMN execution_project TEXT;
ALTER TABLE agent_conversations ADD COLUMN automation_grant_id UUID REFERENCES intelligence_automation_grants(id);
ALTER TABLE agent_conversations ADD COLUMN isolated BOOLEAN NOT NULL DEFAULT false;
DROP INDEX agent_conversations_thread;
CREATE UNIQUE INDEX agent_conversations_thread ON agent_conversations(thread_id) WHERE thread_id IS NOT NULL AND NOT isolated;
ALTER TABLE intelligence_routine_occurrences ADD COLUMN conversation_id UUID REFERENCES agent_conversations(id);
ALTER TABLE intelligence_routine_occurrences ADD COLUMN session_id TEXT;
ALTER TABLE intelligence_events ADD COLUMN context JSONB NOT NULL DEFAULT '{}';
CREATE TABLE intelligence_channel_cursors (
 org_id UUID NOT NULL REFERENCES organizations(id),
 connection_id UUID NOT NULL,
 uid_validity BIGINT NOT NULL,
 after_uid BIGINT NOT NULL DEFAULT 0,
 PRIMARY KEY(org_id,connection_id)
);
CREATE TABLE intelligence_specialists (
 org_id UUID NOT NULL REFERENCES organizations(id),
 conversation_id UUID NOT NULL REFERENCES agent_conversations(id),
 session_id TEXT NOT NULL,
 root_session_id TEXT NOT NULL,
 parent_call_id TEXT NOT NULL,
 specialist TEXT NOT NULL CHECK(specialist IN ('researcher','product-author','architect','planner','delivery-steward','knowledge-curator')),
 state TEXT NOT NULL DEFAULT 'active' CHECK(state IN ('active','cancelled','retired')),
 created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 PRIMARY KEY(conversation_id,session_id)
);
CREATE TABLE intelligence_context_sources (
 org_id UUID NOT NULL REFERENCES organizations(id),
 conversation_id UUID NOT NULL REFERENCES agent_conversations(id),
 source_id UUID NOT NULL,
 source_version BIGINT NOT NULL,
 actor_id UUID NOT NULL REFERENCES users(id),
 policy_revision BIGINT NOT NULL,
 observed_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 PRIMARY KEY(conversation_id,source_id)
);
