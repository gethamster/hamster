-- Source identity is fixed on first delivery activation. Existing threads bind
-- on their next activation. Credentials remain outside the retained snapshot.
CREATE TABLE thread_source_bindings (
    thread_id uuid PRIMARY KEY REFERENCES resources(id) ON DELETE CASCADE,
    project_id uuid NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    repositories jsonb NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    CHECK (jsonb_typeof(repositories) = 'array'
           AND jsonb_array_length(repositories) <= 10
           AND octet_length(repositories::text) <= 65536)
);
CREATE INDEX thread_source_bindings_project_idx ON thread_source_bindings(project_id);
