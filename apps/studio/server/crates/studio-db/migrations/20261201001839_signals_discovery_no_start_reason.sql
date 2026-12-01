-- Why Start work started nothing for an incident whose analysis recommended work, shown
-- once in the incident's Activity. Earlier jobs have no recorded reason.
-- NOT VALID: every existing row is NULL and satisfies the check.
ALTER TABLE signals_discovery_jobs ADD COLUMN no_start_reason text;
ALTER TABLE signals_discovery_jobs ADD CONSTRAINT signals_discovery_jobs_no_start_reason_check
  CHECK (no_start_reason IN ('capacity','permission','timed_out','no_repository')) NOT VALID;
