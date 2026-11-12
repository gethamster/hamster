-- Version 0 retains the mixed unversioned SHA256 and HMAC receipts, including old writers.
-- New writers use version 1 (HMAC only). An exact authorized replay upgrades one receipt.
ALTER TABLE team_messages ADD COLUMN digest_version bigint NOT NULL DEFAULT 0;

-- NOT VALID avoids a scan of retained rows. No digest backfill is required.
ALTER TABLE team_messages
    ADD CONSTRAINT team_messages_digest_version_known
    CHECK (digest_version IN (0,1)) NOT VALID;
