-- Foundry projects can organize work before an execution repository is connected.
ALTER TABLE projects
    ALTER COLUMN backend_tenant_id DROP NOT NULL,
    ALTER COLUMN backend_project_id DROP NOT NULL;

ALTER TABLE projects ADD CONSTRAINT projects_connection_pair CHECK (
    (backend_tenant_id IS NULL AND backend_project_id IS NULL)
    OR (
        backend_tenant_id IS NOT NULL AND length(trim(backend_tenant_id)) > 0
        AND backend_project_id IS NOT NULL AND length(trim(backend_project_id)) > 0
    )
);
