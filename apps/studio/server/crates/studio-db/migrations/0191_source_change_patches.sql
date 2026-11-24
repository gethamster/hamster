-- A change review's patch and per-file counts, kept by the commits they were read between, so
-- opening a change does not download the branch from Our Git again. The diff of `head_sha`
-- against where it last met `base_sha` never changes, so a row is never updated. `format` is
-- the shape Studio wrote it in: a Studio that reads patches differently reads a new format
-- and ignores older rows. A missing row is read from Git again, so rows may be deleted at any
-- time; they go with their repository.
--
-- A merged change's review is read from its row, so a row a source_submissions row names is
-- kept. Studio deletes other rows after 30 days, and rows of an older format, in small
-- batches (`created_at` index). A thread change is kept against its merge base, so commits
-- on the base branch add no rows. Each diff is at most 1 MiB (Studio refuses a larger review).
CREATE TABLE source_change_patches (
    repository_id uuid NOT NULL REFERENCES our_git_repositories(id) ON DELETE CASCADE,
    head_sha text NOT NULL CHECK (head_sha ~ '^[0-9a-f]{40,64}$'),
    base_sha text NOT NULL CHECK (base_sha ~ '^[0-9a-f]{40,64}$'),
    -- squawk-ignore prefer-bigint-over-smallint
    format smallint NOT NULL CHECK (format > 0),
    files jsonb NOT NULL CHECK (jsonb_typeof(files) = 'array'),
    diff text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (repository_id, head_sha, base_sha, format)
);
CREATE INDEX source_change_patches_created_idx ON source_change_patches (created_at);

-- What merging a change's head into its base branch gave, read at `base_sha`: one row per
-- head, replaced when the base moves on. `merge_base_sha` is the one merge base Git found
-- (none when it found several): while the base only gains commits outside the head's own
-- history, it stays the merge base, and the next check fetches only the three commits.
CREATE TABLE source_change_landings (
    repository_id uuid NOT NULL REFERENCES our_git_repositories(id) ON DELETE CASCADE,
    head_sha text NOT NULL CHECK (head_sha ~ '^[0-9a-f]{40,64}$'),
    base_sha text NOT NULL CHECK (base_sha ~ '^[0-9a-f]{40,64}$'),
    merge_base_sha text CHECK (merge_base_sha ~ '^[0-9a-f]{40,64}$'),
    landing text NOT NULL CHECK (landing IN ('clean', 'merged', 'conflict')),
    conflicts jsonb NOT NULL DEFAULT '[]' CHECK (jsonb_typeof(conflicts) = 'array'),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (repository_id, head_sha)
);
CREATE INDEX source_change_landings_updated_idx ON source_change_landings (updated_at);

-- lz4 reads and writes diffs faster than the default. A Postgres built without it keeps the
-- default.
DO $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM pg_settings
        WHERE name = 'default_toast_compression' AND 'lz4' = ANY (enumvals)
    ) THEN
        ALTER TABLE source_change_patches ALTER COLUMN diff SET COMPRESSION lz4;
    END IF;
END
$$;
