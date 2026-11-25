-- thread_nudges: a member's nudge to the person a thread waits on (Threads list, `team_work/nudge.rs`).
-- One per sender, recipient and thread in 24 hours. Rows go with the thread.
CREATE TABLE thread_nudges (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    thread_id uuid NOT NULL REFERENCES resources(id) ON DELETE CASCADE,
    sender_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    recipient_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    note text CHECK (note IS NULL OR char_length(note) <= 500),
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX thread_nudges_recent ON thread_nudges (thread_id, sender_id, recipient_id, created_at DESC);
