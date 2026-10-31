-- Native MCP roots retain their exact live external grant and runtime affinity.
CREATE TABLE intelligence_external_native_sessions (
 conversation_id UUID PRIMARY KEY REFERENCES agent_conversations(id),
 external_grant_id UUID NOT NULL REFERENCES agent_connections(id),
 org_id UUID NOT NULL REFERENCES organizations(id),
 actor_id UUID NOT NULL REFERENCES users(id),
 project_id UUID NOT NULL REFERENCES projects(id),
 root_session_id TEXT NOT NULL CHECK(length(root_session_id) BETWEEN 1 AND 256),
 runtime_url TEXT NOT NULL,
 application_revision TEXT NOT NULL,
 created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 UNIQUE(runtime_url,root_session_id),
 UNIQUE(external_grant_id,root_session_id)
);
