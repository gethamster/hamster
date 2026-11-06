CREATE TABLE source_import_approval_requests (
    id uuid PRIMARY KEY,
    project_id uuid NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    repository_id text NOT NULL,
    base_sha text NOT NULL,
    commit_sha text NOT NULL,
    tree_sha text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    approved_at timestamptz
);

CREATE INDEX source_import_approval_requests_pending
    ON source_import_approval_requests (project_id, created_at, id)
    WHERE approved_at IS NULL;

CREATE VIEW release_approval_queue AS
SELECT id, project_id, thread_id, head_sha, created_at, 'merge'::text AS kind
FROM source_submissions WHERE state = 'pending'
UNION ALL
SELECT id, project_id, NULL::uuid, commit_sha, created_at, 'import'::text
FROM source_import_approval_requests WHERE approved_at IS NULL;
