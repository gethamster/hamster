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
