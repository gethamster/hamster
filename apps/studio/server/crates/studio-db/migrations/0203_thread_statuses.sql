-- Threads list statuses (`team_work/status.rs`).
--
-- thread_nudges: a member's nudge to the person a thread waits on. One per sender, recipient and
-- thread in 24 hours. Rows go with the thread.
CREATE TABLE thread_nudges (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    thread_id uuid NOT NULL REFERENCES resources(id) ON DELETE CASCADE,
    sender_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    recipient_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    note text CHECK (note IS NULL OR char_length(note) <= 500),
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX thread_nudges_recent ON thread_nudges (thread_id, sender_id, recipient_id, created_at DESC);

-- thread_branch_heads: what Our Git said of a completed thread's own branch, kept so no list or
-- thread read asks Git. `ahead`: the branch holds commits its base lacks and is not merged.
-- `refs_version` is the repository's push counter (`source_repository_refs`) read before Git was
-- asked: a later push makes the row stale and a background pass asks again. Whether a change
-- was raised at `head_sha` is read from `source_submissions` on every read, so raising,
-- rejecting or merging a change never makes this row stale.
CREATE TABLE thread_branch_heads (
    thread_id uuid NOT NULL REFERENCES resources(id) ON DELETE CASCADE,
    repository_id uuid NOT NULL,
    full_name text NOT NULL,
    head_sha text NOT NULL DEFAULT '',
    ahead boolean NOT NULL,
    refs_version bigint NOT NULL,
    checked_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (thread_id, repository_id)
);
CREATE INDEX thread_branch_heads_ahead ON thread_branch_heads (thread_id) WHERE ahead;

-- thread_closeouts: how a thread's agent closed out its work. `done` counts only when nothing is
-- still open; `more_coming` keeps the thread out of Done and `reason` is shown as its detail.
-- A newer close-out replaces the older one.
CREATE TABLE thread_closeouts (
    thread_id uuid PRIMARY KEY REFERENCES resources(id) ON DELETE CASCADE,
    kind text NOT NULL CHECK (kind IN ('done', 'more_coming')),
    reason text CHECK (reason IS NULL OR char_length(reason) BETWEEN 1 AND 500),
    set_at timestamptz NOT NULL DEFAULT now(),
    CHECK (kind = 'done' OR reason IS NOT NULL)
);

-- thread_idle_notices: when a thread's creator was told their thread went Idle (24 quiet hours with
-- no close-out; `team_work/idle.rs`). One row per thread, replaced for each idle stretch: a thread
-- that sees new activity after `notified_at` may be told again when it next goes quiet.
CREATE TABLE thread_idle_notices (
    thread_id uuid PRIMARY KEY REFERENCES resources(id) ON DELETE CASCADE,
    recipient_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    notified_at timestamptz NOT NULL DEFAULT now()
);

-- thread_status_overrides: a status a member set by hand. It holds until the thread sees new
-- activity after `set_at`, or the member clears it.
CREATE TABLE thread_status_overrides (
    thread_id uuid PRIMARY KEY REFERENCES resources(id) ON DELETE CASCADE,
    status text NOT NULL CHECK (status IN ('in_progress', 'idle', 'done', 'stopped')),
    set_by uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    set_at timestamptz NOT NULL DEFAULT now()
);
