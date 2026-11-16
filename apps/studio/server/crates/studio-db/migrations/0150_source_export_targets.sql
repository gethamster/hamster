-- A copy of one Our Git repository on another Git host. Our Git owns the base
-- branch; Studio pushes it there after each merge and never reads it back.
-- The access token is in the project secret store; only its reference is here.
CREATE TABLE source_export_targets (
 repository_id UUID PRIMARY KEY REFERENCES our_git_repositories(id) ON DELETE CASCADE,
 project_id UUID NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
 kind TEXT NOT NULL CHECK (kind IN ('github','gitlab','bitbucket','gitea')),
 remote TEXT NOT NULL CHECK (length(remote) BETWEEN 12 AND 2048),
 secret_reference TEXT NOT NULL,
 state TEXT NOT NULL DEFAULT 'pending' CHECK (state IN ('pending','current','diverged','failed')),
 -- The base branch tip Studio last pushed, and the merged revision that was newest then.
 pushed_sha TEXT,
 revision_sha TEXT,
 attempted_at TIMESTAMPTZ,
 -- Failed pushes in a row, for the retry delay, and the lease of the push in progress.
 failures INT NOT NULL DEFAULT 0,
 claimed_until TIMESTAMPTZ,
 created_by UUID NOT NULL REFERENCES users(id),
 created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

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
