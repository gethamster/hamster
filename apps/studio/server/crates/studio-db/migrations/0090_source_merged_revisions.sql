-- Source owns finalization evidence independently of managed build execution.
CREATE TABLE source_merged_revisions (
 id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
 project_id UUID NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
 provider TEXT NOT NULL CHECK (provider IN ('github','our_git')),
 repository_id TEXT NOT NULL CHECK (length(repository_id) BETWEEN 1 AND 256),
 branch_ref TEXT NOT NULL CHECK (branch_ref LIKE 'refs/heads/%' AND length(branch_ref) BETWEEN 12 AND 266),
 commit_sha TEXT NOT NULL CHECK (commit_sha ~ '^([0-9a-f]{40}|[0-9a-f]{64})$'),
 tree_sha TEXT NOT NULL CHECK (tree_sha ~ '^([0-9a-f]{40}|[0-9a-f]{64})$'),
 approval_reference TEXT NOT NULL CHECK (length(approval_reference) BETWEEN 1 AND 1024),
 merged_at TIMESTAMPTZ NOT NULL,
 observed_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 UNIQUE(project_id,provider,repository_id,branch_ref,commit_sha)
);
CREATE INDEX source_merged_revision_history ON source_merged_revisions(project_id,observed_at DESC);
