-- The incident hand-off a member turns on for a project in Settings > Telemetry, with one
-- of their own agent connections. No row means off; the operator's
-- STUDIO_SIGNALS_DISCOVERY_GRANTS_JSON still wins for the projects it names. New table:
-- it starts empty.
CREATE TABLE signals_discovery_settings (
    project_id uuid PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
    org_id uuid NOT NULL REFERENCES organizations(id),
    grant_id uuid NOT NULL REFERENCES agent_connections(id),
    updated_by uuid NOT NULL REFERENCES users(id),
    updated_at timestamptz NOT NULL DEFAULT now()
);
