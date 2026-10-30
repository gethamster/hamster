-- A model proposal is inert until the assigned human authorizes these exact inputs.
CREATE TABLE intelligence_automation_requests (
 id UUID PRIMARY KEY,
 org_id UUID NOT NULL REFERENCES organizations(id),
 actor_id UUID NOT NULL REFERENCES users(id),
 assigned_to UUID NOT NULL REFERENCES users(id),
 conversation_id UUID REFERENCES agent_conversations(id),
 project_id UUID REFERENCES projects(id),
 external_grant_id UUID,
 target_id UUID NOT NULL,
 target_version BIGINT NOT NULL CHECK(target_version>0),
 audience UUID[] NOT NULL,
 policy_revision BIGINT NOT NULL,
 proposal JSONB NOT NULL CHECK(jsonb_typeof(proposal)='object'),
 source_refs JSONB NOT NULL DEFAULT '[]' CHECK(jsonb_typeof(source_refs)='array'),
 operation_id TEXT NOT NULL CHECK(length(operation_id) BETWEEN 1 AND 128),
 request_hash TEXT NOT NULL CHECK(length(request_hash)=64),
 state TEXT NOT NULL DEFAULT 'pending' CHECK(state IN('pending','authorized','denied')),
 expires_at TIMESTAMPTZ NOT NULL,
 grant_id UUID REFERENCES intelligence_automation_grants(id),
 work_ref JSONB,
 authorized_by UUID REFERENCES users(id),
 resolved_at TIMESTAMPTZ,
 created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 FOREIGN KEY(org_id,target_id) REFERENCES resources(org_id,id),
 UNIQUE(org_id,actor_id,operation_id),
 CHECK((state='pending' AND authorized_by IS NULL AND grant_id IS NULL AND work_ref IS NULL) OR
       (state='denied' AND authorized_by IS NOT NULL AND grant_id IS NULL AND work_ref IS NULL) OR
       (state='authorized' AND authorized_by IS NOT NULL AND grant_id IS NOT NULL AND work_ref IS NOT NULL))
);
CREATE INDEX intelligence_automation_requests_inbox ON intelligence_automation_requests(org_id,assigned_to,created_at DESC);
CREATE INDEX intelligence_automation_requests_conversation ON intelligence_automation_requests(conversation_id,created_at DESC);
