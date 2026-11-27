-- Where a member's Supabuild updates reach them (decision "Where should updates reach you?").
-- A webhook or a client's own events subscription already says it per connection; this row holds
-- the member's own choice that no connection holds: 'slack' (direct messages from the
-- instance's Slack app, the member's own opt-in, so it does not wait for the app-wide prompts
-- switch) or 'declined' (never offer the step again). Choosing a destination replaces a decline.
CREATE TABLE member_update_choices (
    org_id uuid NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
    member_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    choice text NOT NULL CHECK (choice IN ('slack', 'declined')),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, member_id)
);

-- A Slack direct message that needs no reply: 'notice' (progress, completion, failure, a
-- teammate's acknowledgement) and 'test' (Send test). Every existing row has an older kind, so
-- the wider check is added NOT VALID and holds for them.
ALTER TABLE chat_prompts DROP CONSTRAINT chat_prompts_kind_check;
ALTER TABLE chat_prompts ADD CONSTRAINT chat_prompts_kind_check
    CHECK (kind IN ('thread_question', 'discovery_input', 'message', 'proposal', 'approval', 'overflow', 'relink', 'notice', 'test')) NOT VALID;
