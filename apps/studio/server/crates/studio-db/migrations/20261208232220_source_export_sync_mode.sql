-- Whether commits made on the other Git host come back into Our Git.
-- mirror_only: Our Git owns the base branch; a remote that moved is 'diverged' until a person acts.
-- two_way: Studio brings remote commits into Our Git without force, then pushes the result.
-- source_export_targets has one row per exported repository and is small.
-- squawk-ignore constraint-missing-not-valid,adding-foreign-key-constraint
ALTER TABLE source_export_targets
    ADD COLUMN sync_mode TEXT NOT NULL DEFAULT 'mirror_only'
        CHECK (sync_mode IN ('mirror_only','two_way')),
    ADD COLUMN sync_mode_set_by UUID REFERENCES users(id),
    -- Why the target is diverged or failed, for the UI and agents; NULL otherwise.
    ADD COLUMN reason TEXT
        CHECK (reason IN ('remote_ahead','conflict','remote_rewritten','unrelated','linear_history')),
    -- What the last reconcile saw: {"remoteSha","ourSha","conflicts":[...],"branch"}.
    ADD COLUMN reconcile JSONB,
    -- An import in progress: the commit being landed on Our Git's base, the base it replaces,
    -- and who asked (NULL when two_way did it).
    ADD COLUMN import_sha TEXT,
    ADD COLUMN import_base_sha TEXT,
    ADD COLUMN import_by UUID REFERENCES users(id),
    -- When Studio last brought remote commits into Our Git; open mirrored pull requests
    -- attempted before it are read again from their host.
    ADD COLUMN imported_at TIMESTAMPTZ;
