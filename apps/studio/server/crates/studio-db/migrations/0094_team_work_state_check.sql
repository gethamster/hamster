-- The lifecycle states team work moves through; validated in a later release.
ALTER TABLE team_work ADD CONSTRAINT team_work_state_check
    CHECK (state = ANY (ARRAY['queued', 'running', 'waiting', 'ready', 'blocked', 'failed', 'completed'])) NOT VALID;
