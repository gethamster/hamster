-- Accepted decision ba50ac49: opt-in 7-30 day external share links for Chief HTML prototypes
-- with instant revocation and an org-level admin kill-switch.

ALTER TABLE organizations
    ADD COLUMN IF NOT EXISTS external_prototype_sharing_enabled boolean NOT NULL DEFAULT false;

CREATE TABLE IF NOT EXISTS media_share_links (
    id uuid PRIMARY KEY,
    org_id uuid NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
    project_id uuid NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    media_id uuid NOT NULL REFERENCES media(id) ON DELETE CASCADE,
    created_by uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    grant_id uuid REFERENCES agent_connections(id) ON DELETE CASCADE,
    key_version bigint NOT NULL CHECK (key_version >= 1),
    created_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL,
    revoked_at timestamptz,
    revoked_by uuid REFERENCES users(id) ON DELETE SET NULL,
    CHECK (expires_at >= created_at + interval '1 day' AND expires_at <= created_at + interval '30 days'),
    CHECK ((revoked_at IS NULL) = (revoked_by IS NULL))
);

CREATE INDEX IF NOT EXISTS media_share_links_media_idx
    ON media_share_links (media_id, created_at DESC);

CREATE INDEX IF NOT EXISTS media_share_links_org_active_idx
    ON media_share_links (org_id, expires_at)
    WHERE revoked_at IS NULL;

CREATE INDEX IF NOT EXISTS media_share_links_expiry_idx
    ON media_share_links (expires_at);
