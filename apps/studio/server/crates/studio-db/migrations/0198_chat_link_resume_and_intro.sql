-- chat_link_offers.event_id: the chat event whose sender got this link offer. When the member
-- confirms the link, that event is queued again, so the person's first message is answered
-- without being sent twice. Only an event received in the offer's lifetime is queued again.
ALTER TABLE chat_link_offers
    ADD COLUMN event_id text CHECK (char_length(event_id) BETWEEN 1 AND 512);

-- chat_intros: the one short private introduction a chat user gets the first time they address
-- the app, once per install.
CREATE TABLE chat_intros (
    install_id uuid NOT NULL REFERENCES chat_installs(id) ON DELETE CASCADE,
    external_user_id text NOT NULL CHECK (char_length(external_user_id) BETWEEN 1 AND 512),
    introduced_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (install_id, external_user_id)
);

-- chat_ask_participants: the people who take part in a chat thread's one ask (accepted decision
-- 9c4e5b21, stage 5): the person who started it, and each linked member who addressed the app
-- there. Each turn runs as the member who spoke. A thread from before this table counts the
-- member its ask last ran as.
CREATE TABLE chat_ask_participants (
    install_id uuid NOT NULL,
    conversation_id text NOT NULL,
    thread_id text NOT NULL,
    member_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    external_user_id text NOT NULL CHECK (char_length(external_user_id) BETWEEN 1 AND 512),
    joined_via text NOT NULL CHECK (joined_via IN ('originator', 'mention', 'addressed_reply')),
    joined_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (install_id, conversation_id, thread_id, external_user_id),
    FOREIGN KEY (install_id, conversation_id, thread_id)
        REFERENCES chat_asks(install_id, conversation_id, thread_id) ON DELETE CASCADE ON UPDATE CASCADE
);
