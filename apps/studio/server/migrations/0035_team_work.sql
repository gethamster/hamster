-- Shared work is explicit; its private runtime conversation is never a read capability.
CREATE TABLE team_work (
    thread_id uuid PRIMARY KEY REFERENCES workspace_threads(id),
    org_id uuid NOT NULL REFERENCES organizations(id),
    project_id uuid NOT NULL REFERENCES resources(id),
    conversation_id uuid NOT NULL UNIQUE REFERENCES agent_conversations(id),
    actor_id uuid NOT NULL REFERENCES users(id),
    grant_id uuid NOT NULL REFERENCES agent_connections(id),
    start_operation text NOT NULL,
    request_sha256 text NOT NULL,
    state text NOT NULL DEFAULT 'queued',
    progress text NOT NULL DEFAULT '',
    updated_at timestamptz NOT NULL DEFAULT now()
);
CREATE TABLE team_questions (
    id uuid PRIMARY KEY,
    thread_id uuid NOT NULL REFERENCES team_work(thread_id),
    operation_id text NOT NULL,
    question text NOT NULL,
    respondent_id uuid NOT NULL REFERENCES users(id),
    answer text,
    answered_by uuid REFERENCES users(id),
    answer_operation text,
    answered_at timestamptz,
    UNIQUE(thread_id, operation_id)
);
CREATE TABLE team_deliveries (
    id uuid PRIMARY KEY,
    thread_id uuid NOT NULL REFERENCES team_work(thread_id),
    question_id uuid UNIQUE REFERENCES team_questions(id),
    text text NOT NULL,
    state text NOT NULL DEFAULT 'queued',
    attempts integer NOT NULL DEFAULT 0,
    next_attempt_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE(thread_id, id)
);
