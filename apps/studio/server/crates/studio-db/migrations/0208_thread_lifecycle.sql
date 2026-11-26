-- Thread lifecycle (accepted decision 3b0dca1d): only Close and Reopen are set by hand, Closed is
-- the one end state, and a thread can record the thread it follows from.
--
-- thread_closures: the latest Close or Reopen of a thread, by its owner or a project admin. Every
-- Close and Reopen is also a thread_activity `outcome` entry (state `closed` or `reopened`), which
-- is the history. `closed` always has a reason: finished, replaced (by `replaced_by`) or dropped.
-- A thread whose delivery was stopped and has no row here reads Closed (dropped) without a row:
-- `team_work/status.rs` maps the stopped state, so every stop path reads the same. A `reopened`
-- row newer than the stop lets that thread read from its facts again.
CREATE TABLE thread_closures (
    thread_id uuid PRIMARY KEY REFERENCES resources(id) ON DELETE CASCADE,
    state text NOT NULL CHECK (state IN ('closed', 'reopened')),
    reason text CHECK (reason IN ('finished', 'replaced', 'dropped')),
    replaced_by uuid REFERENCES resources(id) ON DELETE SET NULL,
    note text CHECK (note IS NULL OR char_length(note) BETWEEN 1 AND 500),
    set_by uuid REFERENCES users(id) ON DELETE SET NULL,
    set_at timestamptz NOT NULL DEFAULT now(),
    CHECK ((state = 'closed') = (reason IS NOT NULL)),
    CHECK (replaced_by IS NULL OR reason = 'replaced')
);

-- The thread a thread follows from: set when new work for a Closed thread starts a new thread, or
-- when a thread is closed as replaced by this one.
ALTER TABLE workspace_threads ADD COLUMN follows_from uuid REFERENCES resources(id) ON DELETE SET NULL;

-- Hand-set statuses end: Close and Reopen are the only statuses a person sets. A thread a member
-- set to Stopped by hand reads Closed (dropped); the other hand statuses (Done, In progress, Idle)
-- held only until new activity, so they go. thread_status_overrides is no longer read, and it now
-- accepts only `closed`, so no hand status can be written to it. It is dropped in a later
-- release; until then a Studio still running the previous release can read it.
INSERT INTO thread_closures (thread_id, state, reason, set_by, set_at)
SELECT thread_id, 'closed', 'dropped', set_by, set_at FROM thread_status_overrides WHERE status = 'stopped'
ON CONFLICT (thread_id) DO NOTHING;
DELETE FROM thread_status_overrides WHERE status <> 'stopped';
ALTER TABLE thread_status_overrides DROP CONSTRAINT thread_status_overrides_status_check;
UPDATE thread_status_overrides SET status = 'closed';
ALTER TABLE thread_status_overrides ADD CONSTRAINT thread_status_overrides_status_check CHECK (status = 'closed');
