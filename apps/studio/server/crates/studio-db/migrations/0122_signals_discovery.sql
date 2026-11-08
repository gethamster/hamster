CREATE TABLE signals_discovery_cursors (
    project_id uuid PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
    grant_id uuid NOT NULL,
    enabled_at timestamptz NOT NULL DEFAULT now(),
    cursor text NOT NULL DEFAULT ''
);

CREATE TABLE signals_discovery_jobs (
    id uuid PRIMARY KEY,
    org_id uuid NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
    project_id uuid NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    source_key text NOT NULL,
    kind text NOT NULL CHECK (kind IN ('incident', 'feedback', 'trace', 'metric')),
    incident_id uuid,
    title text NOT NULL,
    summary text NOT NULL DEFAULT '',
    reference jsonb NOT NULL,
    analysis_input jsonb,
    state text NOT NULL DEFAULT 'pending' CHECK (state IN (
        'pending', 'suggested', 'insufficient_evidence', 'thread_pending', 'started', 'failed'
    )),
    grant_id uuid,
    conversation_id uuid REFERENCES agent_conversations(id) ON DELETE SET NULL,
    dispatched_at timestamptz,
    start_actor_id uuid,
    thread_id uuid REFERENCES workspace_threads(id) ON DELETE SET NULL,
    next_attempt_at timestamptz NOT NULL DEFAULT now(),
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (project_id, source_key),
    UNIQUE (project_id, incident_id),
    UNIQUE (thread_id)
);

-- squawk-ignore require-concurrent-index-creation (The table is empty at creation.)
CREATE INDEX signals_discovery_jobs_due ON signals_discovery_jobs (project_id, next_attempt_at, id)
    WHERE state IN ('pending', 'thread_pending');

-- squawk-ignore require-concurrent-index-creation (The table is empty at creation.)
CREATE INDEX signals_discovery_jobs_suggestions ON signals_discovery_jobs (project_id, created_at DESC, id)
    WHERE kind <> 'incident';
