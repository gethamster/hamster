-- Whether a member chose "Browser only" to hide the sidebar "Connect your agent" prompt
-- for good in an organization (decision "Post-invite connect modal for invited teammates").
-- Modeled on member_update_choices: one row per (org_id, member_id), persisted per member.
CREATE TABLE member_connect_choices (
    org_id uuid NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
    member_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    choice text NOT NULL CHECK (choice IN ('browser_only')),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, member_id)
);
