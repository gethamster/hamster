-- Track active and recent knowledge dreaming runs per project so scheduled and
-- manual reviews cannot overlap or be spammed across tabs, agents, or replicas.
CREATE TABLE knowledge_maintenance_runs (
    id uuid PRIMARY KEY,
    project_id uuid NOT NULL REFERENCES resources(id) ON DELETE CASCADE,
    state text NOT NULL CHECK (state IN ('queued', 'running', 'completed', 'failed')),
    trigger text NOT NULL CHECK (trigger IN ('scheduled', 'manual')),
    requested_by uuid REFERENCES users(id),
    started_at timestamptz NOT NULL DEFAULT now(),
    finished_at timestamptz,
    compared bigint NOT NULL DEFAULT 0,
    repaired bigint NOT NULL DEFAULT 0,
    model_calls bigint NOT NULL DEFAULT 0,
    error text
);

-- Enforce at most one active (queued or running) review per project in the database.
CREATE UNIQUE INDEX knowledge_maintenance_runs_one_active
    ON knowledge_maintenance_runs (project_id)
    WHERE state IN ('queued', 'running');

CREATE INDEX knowledge_maintenance_runs_recent
    ON knowledge_maintenance_runs (project_id, started_at DESC);
