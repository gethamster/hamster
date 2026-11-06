-- Each operation records its exact reviewed inputs before an external GitHub effect.
CREATE TABLE source_review_operations (
    id UUID PRIMARY KEY,
    project_id UUID NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    actor_id UUID NOT NULL REFERENCES users(id),
    change_id TEXT NOT NULL,
    head_sha TEXT NOT NULL,
    base_sha TEXT NOT NULL,
    merge_method TEXT NOT NULL CHECK (merge_method IN ('squash', 'merge', 'rebase')),
    stage TEXT NOT NULL DEFAULT 'pending' CHECK (stage IN ('pending', 'reviewed', 'merged')),
    merge_sha TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
