-- A Verdict check that fails again and again for one cause is started less often after main
-- moves. `failure` is cleared for each new head, so the cause, how often in a row it ended a
-- check, and when it last did are kept beside it. An older Studio ignores the three.
ALTER TABLE verdict_refresh_jobs
    ADD COLUMN repeated_failure text,
    ADD COLUMN repeated_count bigint DEFAULT 0 NOT NULL,
    ADD COLUMN repeated_at timestamptz;
