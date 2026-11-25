-- chat_ask_audiences: who may read what Chief posts for a Discovery ask started from a shared
-- chat conversation (feature faee83e1 section 3.3). The chat worker writes it before the ask is
-- sent, keyed by the ask conversation's creation operation, so it is in place before Chief's
-- first read. Every read the ask's agent makes must then be allowed for each listed member too:
-- the linked members of the channel, or every member who can read the bound project when anyone
-- there is unlinked or the channel is public. A list longer than 500 refuses every read.
-- Rows stay as long as the conversation can continue; a missing row would widen its reads.
CREATE TABLE chat_ask_audiences (
    org_id uuid NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
    actor_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    creation_operation text NOT NULL CHECK (char_length(creation_operation) BETWEEN 1 AND 256),
    audience uuid[] NOT NULL CHECK (cardinality(audience) <= 501),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, actor_id, creation_operation)
);
