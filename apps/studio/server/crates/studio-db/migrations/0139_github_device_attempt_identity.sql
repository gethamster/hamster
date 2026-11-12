-- Polling keeps its existing lifecycle, including successful deletion and cleanup.
-- This identity-only marker survives both so delayed advice cannot become current.
CREATE TABLE github_device_attempt_generations (
    org_id UUID NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    generation UUID NOT NULL,
    PRIMARY KEY (org_id, user_id)
);
INSERT INTO github_device_attempt_generations(org_id,user_id,generation)
    SELECT org_id,user_id,gen_random_uuid() FROM github_device_codes;

-- Existing attempts keep their real expiry; public metadata is unrecoverable.
ALTER TABLE github_device_codes
    ADD COLUMN user_code TEXT,
    ADD COLUMN verification_uri TEXT;
