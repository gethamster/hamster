-- A coding report or an unchanged checkpoint re-commit says the session is alive, not
-- that it progressed. progressed_at moves only with progress; the stall watchdog and
-- the idle backstop read it. Existing rows start at the migration time; no backfill.
ALTER TABLE team_coding_attempts
    ADD COLUMN output_bytes bigint,
    ADD COLUMN progressed_at timestamptz NOT NULL DEFAULT now();

ALTER TABLE team_code_checkpoints ADD COLUMN progressed_at timestamptz NOT NULL DEFAULT now();
