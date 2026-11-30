-- One row per coding-session turn and sandbox generation (accepted decision "Studio keeps one
-- record per coding-session turn and sandbox generation, with when it started and ended").
-- `team_coding_attempts` keeps only the latest turn and generation of an attempt, so earlier
-- turns and sandbox starts lose their activity; this table keeps each of them, so activity and
-- billing can count coding minutes per sandbox start. Times and states only, no output.
--
-- Every `team.coding` report writes it in the same transaction as the attempt row
-- (`team_work::coding_turns`):
--   started_at    the first report of the turn in this generation
--   last_seen_at  the latest report of it
--   ended_at      when the turn ended, with final_state; NULL while it is open
-- final_state:
--   idle, failed, cancelled  the coding session reported the turn's end
--   interrupted              a sandbox stop or replacement, or the thread's stop, ended the
--                            generation it ran in
--   exited_unobserved        the session exited without reporting an end, or a later turn or
--                            generation of the same attempt started first (ended_at is then
--                            its last report)
-- Rows go with their attempt, as the thread's other delivery records do.
CREATE TABLE team_coding_turns (
    thread_id uuid NOT NULL,
    attempt_id text NOT NULL,
    turn bigint NOT NULL CHECK (turn > 0),
    generation bigint NOT NULL CHECK (generation > 0),
    harness text NOT NULL CHECK (harness IN ('claude', 'codex', 'cursor', 'native')),
    started_at timestamptz NOT NULL DEFAULT now(),
    last_seen_at timestamptz NOT NULL DEFAULT now(),
    ended_at timestamptz,
    final_state text CHECK (final_state IN ('idle', 'failed', 'cancelled', 'interrupted', 'exited_unobserved')),
    PRIMARY KEY (thread_id, attempt_id, turn, generation),
    FOREIGN KEY (thread_id, attempt_id) REFERENCES team_coding_attempts (thread_id, attempt_id) ON DELETE CASCADE,
    CHECK ((ended_at IS NULL) = (final_state IS NULL)),
    CHECK (last_seen_at >= started_at),
    CHECK (ended_at IS NULL OR ended_at >= started_at)
);

-- Per sandbox start (thread and generation), and by time for activity and billing windows.
CREATE INDEX team_coding_turns_thread_generation ON team_coding_turns (thread_id, generation);
CREATE INDEX team_coding_turns_started_at ON team_coding_turns (started_at);
