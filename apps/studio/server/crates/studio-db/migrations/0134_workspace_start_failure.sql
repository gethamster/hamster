ALTER TABLE team_workspaces
    ADD COLUMN start_failure_class text,
    ADD COLUMN start_failed_at timestamp with time zone,
    ADD COLUMN start_retry_at timestamp with time zone,
    ADD COLUMN start_attempt_at timestamp with time zone;
