CREATE TABLE agent_conversations (
 id UUID PRIMARY KEY REFERENCES resources(id) ON DELETE CASCADE,
 org_id UUID NOT NULL REFERENCES organizations(id),
 thread_id UUID REFERENCES resources(id),
 project_id UUID NOT NULL REFERENCES projects(id),
 creator_id UUID NOT NULL REFERENCES users(id),
 creation_operation TEXT NOT NULL,
 adam_session_id TEXT,
 created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 UNIQUE(org_id,creator_id,creation_operation)
);
CREATE UNIQUE INDEX agent_conversations_thread ON agent_conversations(thread_id) WHERE thread_id IS NOT NULL;
CREATE TABLE backend_operations (
 org_id UUID NOT NULL REFERENCES organizations(id),
 resource_id UUID NOT NULL REFERENCES resources(id),
 actor_id UUID NOT NULL REFERENCES users(id),
 operation_id TEXT NOT NULL,
 action TEXT NOT NULL,
 request_hash TEXT NOT NULL,
 request JSONB NOT NULL,
 result JSONB,
 state TEXT NOT NULL CHECK(state IN ('pending','dispatching','unknown','complete','rejected')),
 lease_until TIMESTAMPTZ,
 updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 PRIMARY KEY(org_id,actor_id,operation_id)
);
CREATE TABLE backend_runs (
 thread_id UUID PRIMARY KEY REFERENCES resources(id),
 org_id UUID NOT NULL REFERENCES organizations(id),
 project_id UUID NOT NULL REFERENCES projects(id),
 run_id TEXT NOT NULL,
 submission_operation TEXT NOT NULL,
 evidence JSONB NOT NULL DEFAULT '{}',
 updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE TABLE backend_submissions (
 thread_id UUID NOT NULL REFERENCES resources(id),
 actor_id UUID NOT NULL REFERENCES users(id),
 operation_id TEXT NOT NULL,
 objective TEXT NOT NULL,
 artifact_versions JSONB NOT NULL,
 created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 PRIMARY KEY(thread_id,actor_id,operation_id)
);
CREATE TABLE backend_acceptances (
 thread_id UUID NOT NULL REFERENCES resources(id),
 operation_id TEXT NOT NULL,
 actor_id UUID NOT NULL REFERENCES users(id),
 checkpoint JSONB NOT NULL,
 preview JSONB NOT NULL,
 artifact_versions JSONB NOT NULL,
 policy_revision BIGINT NOT NULL,
 proof JSONB NOT NULL,
 created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 PRIMARY KEY(thread_id,operation_id)
);
