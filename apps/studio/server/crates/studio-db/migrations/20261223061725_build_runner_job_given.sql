-- How often a build was handed to its registered Mac. A Mac that lost a build gets it
-- again from the start, a limited number of times.
ALTER TABLE build_runner_jobs ADD COLUMN given bigint NOT NULL DEFAULT 0;
