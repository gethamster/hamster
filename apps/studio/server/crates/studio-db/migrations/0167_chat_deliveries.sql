-- A delivery an ask started, watched from the Slack thread that started it. The ask's answer
-- already says the delivery started. Later phase changes are posted once each.
CREATE TABLE chat_deliveries (
    install_id uuid NOT NULL REFERENCES chat_installs(id) ON DELETE CASCADE,
    conversation_id text NOT NULL CHECK (char_length(conversation_id) BETWEEN 1 AND 512),
    slack_thread_id text NOT NULL CHECK (char_length(slack_thread_id) BETWEEN 1 AND 512),
    delivery_id uuid NOT NULL,
    link_id uuid NOT NULL,
    studio_url text CHECK (char_length(studio_url) <= 2048),
    -- The phase and revision last told to the thread, so a check that finds no change posts nothing.
    last_notice text CHECK (char_length(last_notice) <= 64),
    next_check_at timestamptz NOT NULL DEFAULT now(),
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (install_id, delivery_id)
);
CREATE INDEX chat_deliveries_due ON chat_deliveries (next_check_at);
