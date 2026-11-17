-- Expand the project selection without replacing the single-selection contract.
-- Existing selections are read as a one-provider pool until their next edit.
CREATE TABLE project_build_candidates (
    project_id UUID NOT NULL REFERENCES projects(id),
    connection_id UUID NOT NULL REFERENCES provider_connections(id),
    position INTEGER NOT NULL CHECK (position >= 0 AND position < 32),
    PRIMARY KEY (project_id, connection_id),
    UNIQUE (project_id, position)
);
