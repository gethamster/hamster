-- Organization guidance is immutable, instructions-only content, never an executable package.
ALTER TABLE resources DROP CONSTRAINT resources_registered_kind;
ALTER TABLE resources ADD CONSTRAINT resources_registered_kind CHECK(kind IN ('organization','business_unit','project','thread','document','conversation','attachment','run','preview','release','finding','knowledge','goal','initiative','measure','memory','skill'));
CREATE TABLE intelligence_skills (
 resource_id UUID PRIMARY KEY REFERENCES resources(id),
 org_id UUID NOT NULL REFERENCES organizations(id),
 name TEXT NOT NULL CHECK(name ~ '^[a-z][a-z0-9-]{1,63}$'),
 current_revision BIGINT NOT NULL DEFAULT 1 CHECK(current_revision>0),
 disabled_at TIMESTAMPTZ,
 UNIQUE(org_id,name),
 FOREIGN KEY(org_id,resource_id) REFERENCES resources(org_id,id)
);
CREATE TABLE intelligence_skill_revisions (
 skill_id UUID NOT NULL REFERENCES intelligence_skills(resource_id),
 revision BIGINT NOT NULL CHECK(revision>0),
 title TEXT NOT NULL CHECK(length(title) BETWEEN 1 AND 240),
 description TEXT NOT NULL CHECK(length(description) BETWEEN 1 AND 1000),
 markdown TEXT NOT NULL CHECK(length(markdown) BETWEEN 1 AND 32000),
 roles TEXT[] NOT NULL CHECK(cardinality(roles) BETWEEN 1 AND 7 AND roles <@ ARRAY['chief','researcher','product-author','architect','planner','delivery-steward','knowledge-curator']::TEXT[]),
 enabled BOOLEAN NOT NULL DEFAULT false,
 source_refs JSONB NOT NULL DEFAULT '[]' CHECK(jsonb_typeof(source_refs)='array' AND jsonb_array_length(source_refs)<=250),
 source_policy_revision BIGINT NOT NULL,
 authored_by UUID NOT NULL REFERENCES users(id),
 created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 PRIMARY KEY(skill_id,revision)
);
CREATE TABLE intelligence_guidance_pins (
 org_id UUID NOT NULL REFERENCES organizations(id),
 conversation_id UUID NOT NULL REFERENCES agent_conversations(id),
 execution_id TEXT NOT NULL CHECK(length(execution_id) BETWEEN 1 AND 256),
 skill_id UUID NOT NULL,
 revision BIGINT NOT NULL,
 actor_id UUID NOT NULL REFERENCES users(id),
 policy_revision BIGINT NOT NULL,
 first_served_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 PRIMARY KEY(conversation_id,execution_id,skill_id,revision),
 FOREIGN KEY(skill_id,revision) REFERENCES intelligence_skill_revisions(skill_id,revision)
);
CREATE TABLE intelligence_connection_requests (
 id UUID PRIMARY KEY,
 org_id UUID NOT NULL REFERENCES organizations(id),
 actor_id UUID NOT NULL REFERENCES users(id),
 project_id UUID NOT NULL REFERENCES projects(id),
 ownership TEXT NOT NULL CHECK(ownership IN('personal','organization')),
 provider TEXT NOT NULL CHECK(provider IN('claude','openai','grok','other','slack','email')),
 invocation_id UUID REFERENCES intelligence_invocations(id),
 decision_id UUID REFERENCES intelligence_decisions(id),
 audience UUID[] NOT NULL,
 policy_revision BIGINT NOT NULL,
 operation_id TEXT NOT NULL,
 request_hash TEXT NOT NULL,
 state TEXT NOT NULL DEFAULT 'pending' CHECK(state IN('pending','authorized','denied','expired')),
 connection_id UUID,
 authorized_by UUID REFERENCES users(id),
 expires_at TIMESTAMPTZ NOT NULL DEFAULT now()+interval '1 day',
 created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 UNIQUE(org_id,actor_id,operation_id)
);
