-- One-time approvals for a thread card's change actions (`submit_change`, `approve_change`).
-- `show_thread` mints one for the person, project, action, change and head, and hands it to
-- the card alone, in widget-only `_meta`; the action needs it, so a model that reaches a
-- hidden card tool still can't act. Only the SHA-256 of the approval is kept. It expires at
-- `expires_at`, and its first operation spends it: `operation_id` may replay, nothing else.
CREATE TABLE mcp_card_approvals (
    approval_hash bytea PRIMARY KEY,
    actor_id uuid NOT NULL,
    project_id uuid NOT NULL,
    action text NOT NULL CHECK (action IN ('submit_change', 'approve_change')),
    change_id text NOT NULL,
    head_sha text NOT NULL,
    expires_at timestamptz NOT NULL,
    operation_id uuid
);

CREATE INDEX mcp_card_approvals_expires_at ON mcp_card_approvals (expires_at);
