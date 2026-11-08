ALTER TABLE projects ADD COLUMN archived_at TIMESTAMPTZ;

ALTER TABLE our_git_repositories
    ADD COLUMN access_project_id UUID,
    ADD CONSTRAINT our_git_repositories_access_project_id_fkey
        FOREIGN KEY (access_project_id) REFERENCES projects(id) NOT VALID;

ALTER TABLE thread_source_bindings
    ADD COLUMN checkout_paths JSONB NOT NULL DEFAULT '{}'::jsonb;

-- Replace the index atomically while this migration holds the table lock.
-- squawk-ignore require-concurrent-index-deletion
DROP INDEX our_git_project_selection;
-- This partial index scans only Studio's small source enrollment table.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX our_git_project_selection ON our_git_repositories(project_id) WHERE selected;

-- A repository may keep its existing release backend and credential owner
-- when its active project changes.
CREATE TABLE source_release_scopes (
    project_id UUID NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    provider TEXT NOT NULL CHECK (provider IN ('our_git', 'github')),
    repository_id TEXT NOT NULL,
    backend_tenant_id TEXT NOT NULL,
    backend_project_id TEXT NOT NULL,
    credentials_project_id UUID NOT NULL REFERENCES projects(id),
    PRIMARY KEY (project_id, provider, repository_id),
    UNIQUE (backend_tenant_id, backend_project_id)
);

-- Retain the repository authority that was needed for each Chief conversation.
CREATE TABLE intelligence_repository_sources (
    conversation_id UUID NOT NULL REFERENCES agent_conversations(id) ON DELETE CASCADE,
    repository_id TEXT NOT NULL,
    provider TEXT NOT NULL CHECK (provider IN ('github', 'our_git')),
    access_project_id UUID NOT NULL REFERENCES projects(id),
    PRIMARY KEY (conversation_id, provider, repository_id)
);
