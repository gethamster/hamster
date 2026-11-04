-- Credential values remain in OpenShell. This record binds one scoped provider
-- to a project's repository; old bindings remain addressable by active threads.
CREATE TABLE our_git_repositories (
 id UUID PRIMARY KEY REFERENCES provider_connections(id),
 project_id UUID NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
 full_name TEXT NOT NULL CHECK (length(full_name) BETWEEN 3 AND 255),
 base_branch TEXT NOT NULL CHECK (length(base_branch) BETWEEN 1 AND 255),
 selected BOOLEAN NOT NULL DEFAULT false,
 created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX our_git_project_selection ON our_git_repositories(project_id) WHERE selected;
