-- Who besides its starter may open a Chief conversation in Hamster.
--
-- chat_ask_origins: the Slack channel thread a Chief ask was started from. Each turn in a
-- shared thread is its own ask, owned by the member who spoke, and the thread's chat_asks row
-- moves to the newest one, so the origin of every ask is kept here. A linked member who is in
-- the Slack channel or group conversation and reads the project may open it. Direct messages
-- are never recorded: a conversation one person started on their own stays theirs.
CREATE TABLE chat_ask_origins (
    agent_conversation_id uuid PRIMARY KEY REFERENCES agent_conversations(id) ON DELETE CASCADE,
    install_id uuid NOT NULL REFERENCES chat_installs(id) ON DELETE CASCADE,
    conversation_id text NOT NULL CHECK (char_length(conversation_id) BETWEEN 1 AND 512),
    thread_id text NOT NULL CHECK (char_length(thread_id) BETWEEN 1 AND 512),
    created_at timestamptz NOT NULL DEFAULT now()
);

-- The ask each Slack channel thread follows now. Earlier asks in those threads were not
-- recorded and stay private to their starters (Chief can still add a reader to them).
INSERT INTO chat_ask_origins(agent_conversation_id, install_id, conversation_id, thread_id)
SELECT a.invocation_id, a.install_id, a.conversation_id, a.thread_id
FROM chat_asks a
JOIN agent_conversations c ON c.id = a.invocation_id
WHERE a.conversation_id NOT LIKE 'D%'
ON CONFLICT DO NOTHING;

-- agent_conversation_readers: members the starter of a Chief conversation added through
-- Chief, so they can open it in Hamster too. Reading only: the conversation stays the
-- starter's, and each read still needs the project and every source the conversation used.
CREATE TABLE agent_conversation_readers (
    conversation_id uuid NOT NULL REFERENCES agent_conversations(id) ON DELETE CASCADE,
    member_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    org_id uuid NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
    added_by uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    added_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (conversation_id, member_id)
);
