-- Sandbox capacity report.
-- Owner observations expire independently of the offered sizes. Older owners
-- omit the report and continue to use the existing admission budget.
ALTER TABLE delivery_sandbox_offer ADD COLUMN sandbox_capacity jsonb;

-- Redraw Slack cards when a queue reason changes, without changing queue order,
-- the last activity on the thread, or the delivery's own progress.
ALTER TABLE team_delivery_environments ADD COLUMN sandbox_wait text,
    ADD COLUMN sandbox_wait_at timestamp with time zone;
