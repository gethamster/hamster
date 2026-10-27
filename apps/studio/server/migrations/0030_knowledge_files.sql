-- Knowledge bytes live in versioned object storage, never in this ledger.
CREATE TABLE knowledge_file_heads (
    project_id uuid PRIMARY KEY REFERENCES resources(id),
    revision uuid
);
CREATE TABLE knowledge_file_publications (
    project_id uuid NOT NULL REFERENCES resources(id),
    revision uuid NOT NULL,
    parent_revision uuid,
    actor_id uuid NOT NULL REFERENCES users(id),
    operation_id text NOT NULL,
    request_sha256 text NOT NULL,
    manifest_ref jsonb NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (project_id, revision),
    UNIQUE (project_id, actor_id, operation_id)
);
