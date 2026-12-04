-- Additive sealed-at-rest credential columns for `mcp_event_subscriptions`.
-- Keeping the legacy columns intact and adding nullable `*_sealed` columns preserves
-- backward compatibility with older Studio binaries during rolling deploys and rollbacks.
-- New writes store AES-256-GCM envelopes (`enc:v1:...`) in `*_sealed`, store the non-secret
-- sentinel `whsec_sealed` in `secret` (satisfying the legacy NOT NULL CHECK constraint), and
-- store NULL in `previous_secret` and `auth_header`. Reads prefer `*_sealed` and fall back to
-- the legacy columns for pre-upgrade rows.
ALTER TABLE mcp_event_subscriptions
    ADD COLUMN secret_sealed TEXT,
    ADD COLUMN previous_secret_sealed TEXT,
    ADD COLUMN auth_header_sealed TEXT;
