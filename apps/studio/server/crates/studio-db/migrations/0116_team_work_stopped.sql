-- A member may stop delivery work for good (team.stop); validated in a later release.
ALTER TABLE team_work DROP CONSTRAINT team_work_state_check;
ALTER TABLE team_work ADD CONSTRAINT team_work_state_check
    CHECK (state = ANY (ARRAY['queued', 'running', 'waiting', 'ready', 'blocked', 'failed', 'completed', 'stopped'])) NOT VALID;
