-- Problem reports agents send with System MCP's `submit_feedback` tool: a System tool that failed,
-- misled them or lacked what the task needed. The connection's grant names who sent each
-- one; an optional screenshot lives in knowledge object storage, referenced by `image_ref`.
-- `digest` covers the report's content: the same report from the same member and project
-- within a day is recorded once.
CREATE TABLE mcp_feedback (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    org_id uuid NOT NULL,
    project_id uuid NOT NULL,
    actor_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    grant_id uuid NOT NULL,
    -- The OAuth client, and the MCP client's own name and version when it sent them.
    client_id text NOT NULL,
    client_name text CHECK (char_length(client_name) <= 128),
    client_version text CHECK (char_length(client_version) <= 128),
    kind text NOT NULL CHECK (kind IN ('broken', 'confusing', 'missing', 'idea')),
    tool text CHECK (char_length(tool) <= 200),
    body text NOT NULL CHECK (char_length(body) BETWEEN 1 AND 4000),
    expected text CHECK (char_length(expected) <= 4000),
    error text CHECK (char_length(error) <= 4000),
    image_ref jsonb,
    image_type text CHECK (image_type IN ('image/png', 'image/jpeg', 'image/webp', 'image/gif')),
    digest text NOT NULL CHECK (digest ~ '^[0-9a-f]{64}$'),
    created_at timestamptz NOT NULL DEFAULT now(),
    CHECK ((image_ref IS NULL) = (image_type IS NULL)),
    FOREIGN KEY (org_id, project_id) REFERENCES projects(org_id, id) ON DELETE CASCADE
);

-- The hourly per-person limit counts a sender's recent reports; a repeat is found among them.
CREATE INDEX mcp_feedback_actor_recent ON mcp_feedback (actor_id, created_at);
