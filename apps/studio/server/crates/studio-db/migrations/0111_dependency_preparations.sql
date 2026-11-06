-- Dependency artifacts are independent of project release configuration.
CREATE TABLE project_dependency_preparations (
    project_id uuid NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    repository_id text NOT NULL,
    platform text NOT NULL,
    workspace text NOT NULL,
    ecosystem text NOT NULL,
    fingerprint text NOT NULL,
    source_commit text NOT NULL,
    request jsonb NOT NULL,
    build_id text NOT NULL,
    status jsonb NOT NULL DEFAULT '{}'::jsonb,
    retry_requested boolean NOT NULL DEFAULT false,
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (project_id, repository_id, platform, workspace, ecosystem)
);
-- Published snapshot tables remain as historical evidence. Runtime readers and
-- writers are retired with this release; their identities are never repurposed.
