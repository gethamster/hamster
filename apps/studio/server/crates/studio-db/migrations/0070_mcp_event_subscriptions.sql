-- MCP Events webhook subscriptions (OpenAI's MCP Events profile, MCP 2026-07-28). Each one
-- belongs to the agent connection (grant) that subscribed, and dies with it. The subscriber
-- supplies the `whsec_` signing secret; Studio must sign every delivery with it, so it is kept
-- as given (Studio has no encryption-at-rest key for application columns).
CREATE TABLE mcp_event_subscriptions (
    id text PRIMARY KEY CHECK (id ~ '^sub_[0-9a-f]{32}$'),
    grant_id uuid NOT NULL REFERENCES agent_connections(id) ON DELETE CASCADE,
    event text NOT NULL CHECK (event IN ('discovery.updated', 'thread.updated')),
    arguments jsonb NOT NULL CHECK (jsonb_typeof(arguments) = 'object'),
    url text NOT NULL CHECK (char_length(url) <= 2048),
    secret text NOT NULL CHECK (secret ~ '^whsec_' AND char_length(secret) <= 128),
    expires_at timestamptz,
    -- Stored changes after this instant (less a small overlap) are still to be observed.
    observed_through timestamptz NOT NULL DEFAULT now(),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX mcp_event_subscriptions_grant ON mcp_event_subscriptions(grant_id);

-- The last state each subscription observed for one invocation or thread. A change is
-- claimed by replacing this row, so one Studio replica emits it exactly once.
CREATE TABLE mcp_event_observations (
    subscription_id text NOT NULL REFERENCES mcp_event_subscriptions(id) ON DELETE CASCADE,
    resource_id uuid NOT NULL,
    state_key text NOT NULL,
    revision bigint NOT NULL DEFAULT 1 CHECK (revision > 0),
    observed_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (subscription_id, resource_id)
);
