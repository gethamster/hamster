-- The Signals scope a project's first application credential was issued under, kept for a
-- project with no repository connection: connecting one later must not move its telemetry
-- away from the credentials already writing there. New table: it starts empty.
CREATE TABLE project_telemetry_scopes (
    project_id uuid PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
    backend_tenant_id text NOT NULL,
    backend_project_id text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (backend_tenant_id, backend_project_id)
);
