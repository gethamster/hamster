-- Product acceptance references exact published bytes; it never stores document content.
CREATE TABLE knowledge_file_acceptances (
    id uuid PRIMARY KEY,
    project_id uuid NOT NULL REFERENCES resources(id),
    thread_id uuid NOT NULL REFERENCES workspace_threads(id),
    file_id uuid NOT NULL,
    revision uuid NOT NULL,
    previous_revision uuid,
    applicability text NOT NULL,
    actor_id uuid NOT NULL REFERENCES users(id),
    operation_id text NOT NULL,
    accepted_at timestamptz NOT NULL DEFAULT now(),
    FOREIGN KEY(project_id, revision) REFERENCES knowledge_file_publications(project_id, revision),
    UNIQUE(project_id, actor_id, operation_id)
);
CREATE TABLE knowledge_file_accepted_heads (
    project_id uuid NOT NULL REFERENCES resources(id),
    file_id uuid NOT NULL,
    acceptance_id uuid NOT NULL REFERENCES knowledge_file_acceptances(id),
    PRIMARY KEY(project_id, file_id)
);

CREATE TABLE knowledge_file_proposals (
    thread_id uuid NOT NULL REFERENCES workspace_threads(id),
    file_id uuid NOT NULL,
    revision uuid NOT NULL,
    project_id uuid NOT NULL REFERENCES resources(id),
    expected_accepted_revision uuid,
    applicability text NOT NULL,
    PRIMARY KEY(thread_id, file_id),
    FOREIGN KEY(project_id, revision) REFERENCES knowledge_file_publications(project_id, revision)
);
