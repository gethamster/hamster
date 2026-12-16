-- Default external prototype sharing to ON as an organization admin kill-switch while staying
-- strictly rollback-safe (additive DDL only; no ALTER COLUMN SET DEFAULT or migration-time UPDATE).
--
-- NULL means no explicit post-migration override has been recorded yet:
--   * organizations that never explicitly disabled sharing resolve to enabled (true),
--   * organizations that explicitly disabled sharing via `organization.external_prototype_sharing_updated`
--     with `enabled = false` while `external_prototype_sharing_enabled = false` remain disabled (false).
-- Every toggle via `set_org_sharing_enabled` writes both `external_prototype_sharing_override` and
-- `external_prototype_sharing_enabled` so rollback to the prior Studio release stays consistent.

ALTER TABLE organizations
    ADD COLUMN IF NOT EXISTS external_prototype_sharing_override boolean;
