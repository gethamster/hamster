-- How often a build was handed to its registered Mac. A Mac that lost a build gets it
-- again from the start, a limited number of times. It is no column of build_runner_jobs,
-- because a Studio that still runs during the update reads that table with SELECT *.
CREATE TABLE build_runner_handouts (
    operation_id uuid PRIMARY KEY REFERENCES build_runner_jobs(operation_id) ON DELETE CASCADE,
    given bigint NOT NULL
);
