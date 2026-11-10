-- An agent connection can cover more projects than the one it was made for. Its home project
-- stays in agent_connections.project_id; each further project the member chose is a row here,
-- in the connection's own organization. An existing connection has no rows, so it covers its
-- home project only, as before. Rows end with the connection.
CREATE TABLE agent_connection_projects (
    connection_id uuid NOT NULL REFERENCES agent_connections(id) ON DELETE CASCADE,
    org_id uuid NOT NULL,
    project_id uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (connection_id, project_id),
    FOREIGN KEY (org_id, project_id) REFERENCES projects(org_id, id)
);

-- Whether a connection covers a project: its home project, or one the member added to it.
-- Coverage is not permission: every call still checks the member's live policy on the project.
CREATE FUNCTION agent_connection_covers(connection uuid, project uuid) RETURNS boolean
    LANGUAGE sql STABLE
    AS $$
    SELECT EXISTS(
        SELECT 1 FROM agent_connections c
        WHERE c.id = connection
          AND (c.project_id = project
               OR EXISTS(SELECT 1 FROM agent_connection_projects p
                         WHERE p.connection_id = c.id AND p.project_id = project AND p.org_id = c.org_id))
    )
$$;
