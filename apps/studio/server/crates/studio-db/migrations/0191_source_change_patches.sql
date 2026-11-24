-- A change review's patch and per-file counts, kept by the commits they were read between, so
-- opening a change does not download the branch from Our Git again. The diff of `head_sha`
-- against where it last met `base_sha` never changes, so a row is never updated. `format` is
-- the shape Studio wrote it in: a Studio that reads patches differently reads a new format
-- and ignores older rows. A missing row is read from Git again, so rows may be deleted at any
-- time; they go with their repository.
--
-- Rows are kept, merged changes included: a merged change's review is read from its row.
-- Ceiling: one row per (base, head) raised, submitted or reviewed, each at most 1 MiB of diff
-- (Studio refuses a larger review). A change raised again at a new head leaves its older row.
-- If space matters, delete rows no source_submissions row names and older than N days.
CREATE TABLE source_change_patches (
    repository_id uuid NOT NULL REFERENCES our_git_repositories(id) ON DELETE CASCADE,
    base_sha text NOT NULL CHECK (base_sha ~ '^[0-9a-f]{40,64}$'),
    head_sha text NOT NULL CHECK (head_sha ~ '^[0-9a-f]{40,64}$'),
    format integer NOT NULL,
    files jsonb NOT NULL,
    diff text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (repository_id, base_sha, head_sha, format)
);
