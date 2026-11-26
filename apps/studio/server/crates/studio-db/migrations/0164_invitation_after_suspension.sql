-- A suspended member who accepts an invitation is restored only by an invitation issued
-- after the suspension. `issued_at` is when an invitation was created or last renewed;
-- `suspended_at` is when a membership was last suspended, and null while it is active.
-- Rows from before these columns carry this migration's time on both sides, so no earlier
-- invitation restores an earlier suspension.
ALTER TABLE identity_invitations
    ADD COLUMN issued_at timestamptz NOT NULL DEFAULT now();

ALTER TABLE memberships
    ADD COLUMN suspended_at timestamptz;

UPDATE memberships SET suspended_at = now() WHERE NOT active;
