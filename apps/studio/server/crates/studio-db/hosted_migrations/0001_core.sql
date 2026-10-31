CREATE TABLE users (
    id UUID PRIMARY KEY,
    google_subject TEXT UNIQUE,
    email TEXT,
    name TEXT NOT NULL,
    active BOOLEAN NOT NULL DEFAULT TRUE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE TABLE organizations (
    id UUID PRIMARY KEY,
    name TEXT NOT NULL,
    slug TEXT UNIQUE NOT NULL,
    auth_revision BIGINT NOT NULL DEFAULT 1,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE TABLE memberships (
    org_id UUID NOT NULL REFERENCES organizations(id),
    user_id UUID NOT NULL REFERENCES users(id),
    kind TEXT NOT NULL DEFAULT 'member' CHECK (kind IN ('member','guest')),
    active BOOLEAN NOT NULL DEFAULT TRUE,
    PRIMARY KEY(org_id,user_id)
);
CREATE TABLE business_units (
    id UUID PRIMARY KEY,
    org_id UUID NOT NULL REFERENCES organizations(id),
    parent_id UUID,
    name TEXT NOT NULL,
    UNIQUE(org_id,id),
    FOREIGN KEY(org_id,parent_id) REFERENCES business_units(org_id,id)
);
CREATE TABLE projects (
    id UUID PRIMARY KEY,
    org_id UUID NOT NULL REFERENCES organizations(id),
    unit_id UUID,
    name TEXT NOT NULL,
    slug TEXT NOT NULL,
    backend_tenant_id TEXT NOT NULL,
    backend_project_id TEXT NOT NULL,
    UNIQUE(org_id,id),
    UNIQUE(org_id,slug),
    FOREIGN KEY(org_id,unit_id) REFERENCES business_units(org_id,id)
);
CREATE TABLE resources (
    id UUID PRIMARY KEY,
    org_id UUID NOT NULL REFERENCES organizations(id),
    project_id UUID,
    parent_id UUID,
    kind TEXT NOT NULL,
    private BOOLEAN NOT NULL DEFAULT FALSE,
    creator_id UUID NOT NULL REFERENCES users(id),
    data JSONB NOT NULL DEFAULT '{}',
    version BIGINT NOT NULL DEFAULT 1,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE(org_id,id),
    FOREIGN KEY(org_id,parent_id) REFERENCES resources(org_id,id),
    FOREIGN KEY(org_id,project_id) REFERENCES projects(org_id,id),
    CHECK(parent_id IS NULL OR parent_id <> id)
);
CREATE INDEX resources_parent ON resources(org_id,parent_id);
CREATE INDEX resources_project_kind ON resources(org_id,project_id,kind,id);
CREATE TABLE commands (
    org_id UUID NOT NULL REFERENCES organizations(id),
    actor_id UUID NOT NULL REFERENCES users(id),
    operation_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    payload_hash TEXT NOT NULL,
    request JSONB NOT NULL,
    result JSONB,
    state TEXT NOT NULL DEFAULT 'pending',
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY(org_id,actor_id,operation_id)
);
CREATE TABLE audit_events (
    id BIGSERIAL PRIMARY KEY,
    org_id UUID NOT NULL REFERENCES organizations(id),
    actor_id UUID REFERENCES users(id),
    resource_id UUID,
    action TEXT NOT NULL,
    data JSONB NOT NULL DEFAULT '{}',
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX audit_events_org_cursor ON audit_events(org_id,id);
