-- One notification profile per member, per organization, per destination.
-- `target` is the literal 'slack' or an agent connection id. No backfill:
-- a missing row keeps the previous reach rules until the member chooses.
CREATE TABLE member_notification_profiles (
    org_id uuid NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
    member_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    target text NOT NULL CHECK (char_length(target) BETWEEN 1 AND 64),
    profile text NOT NULL CHECK (profile = ANY (ARRAY['all'::text, 'balanced'::text, 'none'::text])),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, member_id, target)
);
