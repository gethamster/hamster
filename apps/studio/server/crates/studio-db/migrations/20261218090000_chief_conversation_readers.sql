-- Who besides its starter may open a Chief conversation in Hamster.
--
-- chat_ask_origins: the Slack channel thread a Chief ask was started from. Each turn in a
-- shared thread is its own ask, owned by the member who spoke, and the thread's chat_asks row
-- moves to the newest one, so the origin of every ask is kept here. A linked member who is in
-- the Slack channel or group conversation and reads the project may open it. Direct messages
-- are never recorded: a conversation one person started on their own stays theirs.
-- Forward only: asks from before this table were started while only their starter could open
-- them, so none is recorded after the fact; their starter can still add a reader.
-- continued_elsewhere_at: when the starter first sent the conversation a message from outside
-- the chat app (Hamster or MCP). From then on it is no longer only the Slack conversation, and
-- the channel's members no longer open it by being there.
CREATE TABLE chat_ask_origins (
    agent_conversation_id uuid PRIMARY KEY REFERENCES agent_conversations(id) ON DELETE CASCADE,
    install_id uuid NOT NULL REFERENCES chat_installs(id) ON DELETE CASCADE,
    conversation_id text NOT NULL CHECK (char_length(conversation_id) BETWEEN 1 AND 512),
    thread_id text NOT NULL CHECK (char_length(thread_id) BETWEEN 1 AND 512),
    created_at timestamptz NOT NULL DEFAULT now(),
    continued_elsewhere_at timestamptz
);

-- agent_conversation_readers: members the starter of a Chief conversation added through
-- Chief, so they can open it in Hamster too. Reading only: the conversation stays the
-- starter's, and each read still needs the project and every source the conversation used.
-- The starter can remove one the same way.
CREATE TABLE agent_conversation_readers (
    conversation_id uuid NOT NULL REFERENCES agent_conversations(id) ON DELETE CASCADE,
    member_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    org_id uuid NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
    added_by uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    added_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (conversation_id, member_id)
);
