-- Slack direct messages both ways (docs: the chat flow decision, stage 7). An item that waits
-- for a linked member is sent to their direct conversation with the app as one prompt, and a
-- reply under it, or a button on it, answers the item as that member.
--
-- chat_prompts: one row per prompt. The row is inserted before the post, so the unique key sends
-- each item once per app and chat user, also across a new link. It holds ids, the one-sentence
-- summary and option labels; never a teammate message's body, which is read again at post time.
-- conversation_id and message_ts are set once the post is made. For a question in a chat thread
-- that started the ask, message_ts is that thread's root, so several rows can share it.
-- kind 'overflow' is the one "more items wait" message per member and hour (request_id holds the
-- hour), so it has its own once-only key and does not count toward the hourly limit. kind
-- 'relink' is the one "link again" message when a link's connection ends (target_id is the link).
CREATE TABLE chat_prompts (
    id uuid PRIMARY KEY,
    install_id uuid NOT NULL REFERENCES chat_installs(id) ON DELETE CASCADE,
    external_user_id text NOT NULL CHECK (char_length(external_user_id) BETWEEN 1 AND 512),
    conversation_id text CHECK (char_length(conversation_id) <= 512),
    message_ts text CHECK (char_length(message_ts) <= 64),
    kind text NOT NULL CHECK (kind IN ('thread_question', 'discovery_input', 'message', 'proposal', 'approval', 'overflow', 'relink')),
    target_id uuid NOT NULL,
    request_id text NOT NULL DEFAULT '' CHECK (char_length(request_id) <= 512),
    detail jsonb NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(detail) = 'object'),
    attempts integer NOT NULL DEFAULT 0,
    state text NOT NULL DEFAULT 'open' CHECK (state IN ('open', 'answered', 'closed')),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX chat_prompts_once ON chat_prompts (install_id, external_user_id, kind, target_id, request_id);
CREATE INDEX chat_prompts_message ON chat_prompts (install_id, conversation_id, message_ts) WHERE message_ts IS NOT NULL;
CREATE INDEX chat_prompts_unposted ON chat_prompts (created_at) WHERE message_ts IS NULL AND state = 'open';

-- Per member: `/hamster dm off` stops prompts. Per app: off until an admin turns it on.
ALTER TABLE chat_links ADD COLUMN dm_prompts boolean NOT NULL DEFAULT true;
ALTER TABLE chat_installs ADD COLUMN dm_prompts_enabled boolean NOT NULL DEFAULT false;

-- A linked member's prompts come from MCP Events subscriptions of origin 'chat' on the member's
-- link connection. Every existing row is 'client' or 'studio', so the wider check is added
-- NOT VALID and holds for them.
ALTER TABLE mcp_event_subscriptions DROP CONSTRAINT mcp_event_subscriptions_origin_check;
ALTER TABLE mcp_event_subscriptions ADD CONSTRAINT mcp_event_subscriptions_origin_check
    CHECK (origin IN ('client', 'studio', 'chat')) NOT VALID;
