-- Additive hot-path indexes for background vocabulary evidence expiration,
-- sweep deduplication, quiet-term detection, and revoked-reference checks.

-- squawk-ignore require-concurrent-index-creation
CREATE INDEX vocabulary_evidence_expires
    ON vocabulary_evidence (expires_at)
    WHERE state IN ('pending', 'held');

-- squawk-ignore require-concurrent-index-creation
CREATE INDEX vocabulary_evidence_digest
    ON vocabulary_evidence (project_id, digest);

-- squawk-ignore require-concurrent-index-creation
CREATE INDEX vocabulary_evidence_recent_shared
    ON vocabulary_evidence (project_id, captured_at DESC)
    WHERE NOT private AND excerpt IS NOT NULL;

-- squawk-ignore require-concurrent-index-creation
CREATE INDEX vocabulary_evidence_revoked
    ON vocabulary_evidence (project_id)
    WHERE state = 'revoked';
