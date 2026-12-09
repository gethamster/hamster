-- Standing project authority and its bounded review schedule. No grant is implicit.
CREATE TABLE knowledge_maintenance_projects (
    project_id uuid PRIMARY KEY REFERENCES resources(id) ON DELETE CASCADE,
    granted_by uuid NOT NULL REFERENCES users(id),
    enabled boolean NOT NULL,
    comparisons bigint NOT NULL CHECK (comparisons BETWEEN 1 AND 12),
    next_review timestamptz NOT NULL DEFAULT now(),
    cursor_id uuid,
    model_calls bigint NOT NULL DEFAULT 0,
    last_review timestamptz
);
CREATE INDEX knowledge_maintenance_due ON knowledge_maintenance_projects(next_review) WHERE enabled;

-- Store immutable evidence pointers, never document or conversation text.
CREATE TABLE knowledge_maintenance_reviews (
    id uuid PRIMARY KEY,
    project_id uuid NOT NULL REFERENCES resources(id) ON DELETE CASCADE,
    survivor uuid NOT NULL,
    other_id uuid NOT NULL,
    fingerprint text NOT NULL,
    reviewed_revision uuid NOT NULL,
    result_revision uuid,
    undone_revision uuid,
    reason text NOT NULL,
    model_used boolean NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (project_id, fingerprint)
);
CREATE INDEX knowledge_maintenance_recent ON knowledge_maintenance_reviews(project_id, created_at DESC);
CREATE INDEX knowledge_maintenance_result ON knowledge_maintenance_reviews(project_id, result_revision) WHERE result_revision IS NOT NULL;
CREATE INDEX knowledge_maintenance_undone ON knowledge_maintenance_reviews(project_id, undone_revision) WHERE undone_revision IS NOT NULL;
