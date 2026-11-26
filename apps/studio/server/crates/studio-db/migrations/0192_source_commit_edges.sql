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

-- The version of an Our Git repository's refs. Studio's `/git/` route, which every push passes,
-- gives it a new number from the sequence when a push starts and again when its answer ends. A
-- Releases list read keeps its branch comparison while the version is the same, so a poll with
-- no push asks Our Git nothing. Numbers only rise and are never reused, also when a row is
-- deleted; a missing row is version 0. Rows are one per repository name.
CREATE SEQUENCE source_repository_refs_version AS bigint;
CREATE TABLE source_repository_refs (
    full_name text PRIMARY KEY CHECK (char_length(full_name) BETWEEN 1 AND 512),
    version bigint NOT NULL
);
