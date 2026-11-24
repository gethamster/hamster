-- Commit parent edges of an Our Git repository, kept so that Studio does not read a long history
-- from Our Git again after a restart, and so that every Studio replica shares what any of them
-- read. Branch metadata (is this thread merged, ahead or held against the base) needs the commit
-- graph between a thread head and the base. A commit's parents never change, so a row is never
-- updated and never stale; rows hold hashes only, no content. A missing row is read from Our Git
-- again, so rows may be deleted at any time; they go with their repository.
-- Ceiling: one row per commit Studio has read for the repository (about 130 bytes of hashes each
-- plus the parents; 200,000 commits are the most Studio reads for one repository).
CREATE TABLE source_commit_edges (
    repository_id uuid NOT NULL REFERENCES our_git_repositories(id) ON DELETE CASCADE,
    sha text NOT NULL CHECK (sha ~ '^[0-9a-f]{40,64}$'),
    parents text[] NOT NULL CHECK (cardinality(parents) <= 64),
    PRIMARY KEY (repository_id, sha)
);
