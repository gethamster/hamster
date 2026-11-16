ALTER TABLE provider_connections ADD COLUMN secret_reference TEXT;
CREATE TABLE project_build_connections (
 project_id UUID PRIMARY KEY REFERENCES projects(id),
 connection_id UUID NOT NULL REFERENCES provider_connections(id),
 updated_by UUID NOT NULL REFERENCES users(id),
 updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE TABLE build_connection_projects (
 connection_id UUID NOT NULL REFERENCES provider_connections(id),
 project_id UUID NOT NULL REFERENCES projects(id),
 PRIMARY KEY(connection_id, project_id)
);
