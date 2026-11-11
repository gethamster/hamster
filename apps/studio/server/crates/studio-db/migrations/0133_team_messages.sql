-- Direct messages between project members, sent from their own agent connections
-- (System MCP `message teammates`). A message goes to one or more teammates; each
-- recipient answers it once with a reply (a new message back) or acknowledges it.
-- `operation_id` is the sender's idempotency key; `digest` covers the body, the message a
-- reply answers, and a new message's recipients, so the same key with a different message
-- is a conflict.
CREATE TABLE team_messages (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    org_id uuid NOT NULL,
    project_id uuid NOT NULL,
    sender_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    reply_to uuid REFERENCES team_messages(id) ON DELETE SET NULL,
    body text NOT NULL CHECK (char_length(body) BETWEEN 1 AND 4000),
    operation_id text NOT NULL CHECK (char_length(operation_id) BETWEEN 1 AND 128),
    digest text NOT NULL CHECK (digest ~ '^[0-9a-f]{64}$'),
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (project_id, sender_id, operation_id),
    FOREIGN KEY (org_id, project_id) REFERENCES projects(org_id, id) ON DELETE CASCADE
);

-- The sender's sent list and hourly limit.
CREATE INDEX team_messages_sender_recent ON team_messages (project_id, sender_id, created_at);
-- Finds a message's replies.
CREATE INDEX team_messages_reply_to ON team_messages (reply_to) WHERE reply_to IS NOT NULL;

CREATE TABLE team_message_recipients (
    message_id uuid NOT NULL REFERENCES team_messages(id) ON DELETE CASCADE,
    recipient_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    state text NOT NULL DEFAULT 'pending' CHECK (state IN ('pending', 'replied', 'acknowledged')),
    responded_at timestamptz,
    PRIMARY KEY (message_id, recipient_id),
    CHECK ((state = 'pending') = (responded_at IS NULL))
);

-- A member's inbox.
CREATE INDEX team_message_recipients_inbox ON team_message_recipients (recipient_id, message_id);

-- Webhooks and subscriptions may name message.updated. Existing rows name only the earlier
-- events, so the widened check holds for them; NOT VALID skips the table scan.
ALTER TABLE mcp_event_subscriptions DROP CONSTRAINT mcp_event_subscriptions_event_check;
ALTER TABLE mcp_event_subscriptions
    ADD CONSTRAINT mcp_event_subscriptions_event_check
    CHECK (event IN ('discovery.updated', 'thread.updated', 'decision.requested', 'setup.updated', 'message.updated')) NOT VALID;
