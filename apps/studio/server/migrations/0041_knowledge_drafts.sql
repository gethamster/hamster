-- Durable private draft checkpoints for a Chief working copy (ADR 0006).
-- Content lives in object storage as exact versions; this row is the receipt.
CREATE TABLE knowledge_draft_checkpoints (
    id uuid PRIMARY KEY,
    project_id uuid NOT NULL REFERENCES projects(id),
    conversation_id uuid NOT NULL REFERENCES agent_conversations(id),
    actor_id uuid NOT NULL REFERENCES users(id),
    operation_id text NOT NULL,
    request_sha256 text NOT NULL,
    base_revision uuid,
    manifest jsonb NOT NULL,
    file_count integer NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (conversation_id, operation_id)
);
CREATE INDEX knowledge_draft_latest ON knowledge_draft_checkpoints(conversation_id, created_at DESC);

-- Chief delegation: one thread per Chief operation, bound to an exact accepted revision.
ALTER TABLE team_work ADD COLUMN scope_binding jsonb;
CREATE TABLE team_delegations (
    conversation_id uuid NOT NULL REFERENCES agent_conversations(id),
    operation_id text NOT NULL,
    request_sha256 text NOT NULL,
    thread_id uuid NOT NULL REFERENCES team_work(thread_id),
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (conversation_id, operation_id)
);
