-- When a private memory run was given its snapshot, and with it the texts it learns from. An answer
-- settles those texts and deletes them, so Studio refuses one from a run that never got them.
--
-- NULL for the runs before this column. One that is still open reads its snapshot again.
-- A column without a default changes the catalog only and rewrites no row.
ALTER TABLE memory_dream_runs ADD COLUMN snapshot_given_at timestamptz;
