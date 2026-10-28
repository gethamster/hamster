-- ADR 0006: one team knowledge workspace per project, hosting many Chief sessions.
CREATE TABLE team_workspaces (
    project_id uuid PRIMARY KEY REFERENCES projects(id),
    org_id uuid NOT NULL REFERENCES organizations(id),
    phase text NOT NULL DEFAULT 'requested' CHECK (phase IN ('requested','starting','active','lost')),
    generation bigint NOT NULL DEFAULT 0,
    sandbox_id text,
    sandbox_name text,
    route_url text,
    lost_reason text,
    replaced_sandbox_ids text[] NOT NULL DEFAULT '{}',
    updated_at timestamptz NOT NULL DEFAULT now()
);
CREATE TABLE team_workspace_bindings (
    id uuid PRIMARY KEY,
    project_id uuid NOT NULL REFERENCES team_workspaces(project_id),
    generation bigint NOT NULL CHECK (generation > 0),
    sandbox_id text NOT NULL,
    sandbox_name text NOT NULL,
    route_url text NOT NULL,
    state text NOT NULL DEFAULT 'active' CHECK (state IN ('active','revoked')),
    created_at timestamptz NOT NULL DEFAULT now(),
    revoked_at timestamptz,
    revoke_reason text,
    UNIQUE (project_id, generation)
);
CREATE UNIQUE INDEX team_workspace_one_active ON team_workspace_bindings(project_id) WHERE state = 'active';
