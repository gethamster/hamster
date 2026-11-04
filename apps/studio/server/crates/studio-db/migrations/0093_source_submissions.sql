-- Source approval and merge recovery remain available with Releases disabled.
CREATE TABLE source_submissions (
 id UUID PRIMARY KEY,
 project_id UUID NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
 thread_id UUID NOT NULL REFERENCES resources(id) ON DELETE CASCADE,
 repository_id UUID NOT NULL REFERENCES our_git_repositories(id),
 base_sha TEXT NOT NULL,
 head_sha TEXT NOT NULL,
 tree_sha TEXT NOT NULL,
 state TEXT NOT NULL DEFAULT 'pending' CHECK (state IN ('pending','approved','merged','held')),
 requested_by UUID NOT NULL REFERENCES users(id),
 approved_by UUID REFERENCES users(id),
 approved_at TIMESTAMPTZ,
 merge_sha TEXT,
 created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
