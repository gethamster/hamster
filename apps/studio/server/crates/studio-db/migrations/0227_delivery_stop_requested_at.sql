-- When Studio asked a thread environment to stop or suspend (`team_work::minion`). A stop
-- waits for the agent's turn to end for at most a grace period from this time, then cuts
-- the turn off, and a sweep stops any environment asked long ago that is still allocated.
-- NULL while nothing asked it to stop.
ALTER TABLE team_delivery_environments
    ADD COLUMN stop_requested_at timestamptz;

-- Environments already waiting in a stop start their grace period now.
UPDATE team_delivery_environments
    SET stop_requested_at = now()
    WHERE phase IN ('suspend_requested', 'quiesced', 'suspending');
