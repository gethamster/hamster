-- The pull request on another Git host that copies one thread's change. Review and
-- merge stay in Supabuild; Studio opens the copy when the change is submitted and
-- closes it when the change is rejected. One row per repository and thread.
CREATE TABLE source_export_pulls (
 repository_id UUID NOT NULL REFERENCES source_export_targets(repository_id) ON DELETE CASCADE,
 thread_id UUID NOT NULL,
 -- The submitted commit Studio last pushed to the thread's branch on the other host.
 head_sha TEXT,
 number TEXT,
 url TEXT,
 open BOOLEAN NOT NULL DEFAULT false,
 -- Failed attempts in a row, for the retry delay, and the lease of the attempt in progress.
 failures INT NOT NULL DEFAULT 0,
 attempted_at TIMESTAMPTZ,
 claimed_until TIMESTAMPTZ,
 updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 PRIMARY KEY (repository_id, thread_id)
);
