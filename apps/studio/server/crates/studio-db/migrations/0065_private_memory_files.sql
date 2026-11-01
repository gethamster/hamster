-- Private memory (ADR 0011): fact content lives in versioned OKF files in object storage.
-- These tables are the control plane: publication heads and receipts, a derived recall
-- projection, deletion controls, dreaming evidence, jobs and private lesson offers.
-- Legacy intelligence_memory rows migrate per owner on first use or `studio memory migrate`
-- and are removed by a later contract migration once every installation has migrated.

CREATE TABLE memory_heads (
    org_id uuid NOT NULL REFERENCES organizations(id),
    owner_id uuid NOT NULL REFERENCES users(id),
    revision uuid,
    sequence bigint NOT NULL DEFAULT 0,
    suppression_sequence bigint NOT NULL DEFAULT 0,
    legacy_migrated_at timestamptz,
    PRIMARY KEY (org_id, owner_id)
);

CREATE TABLE memory_publications (
    revision uuid PRIMARY KEY,
    org_id uuid NOT NULL,
    owner_id uuid NOT NULL,
    parent_revision uuid,
    sequence bigint NOT NULL,
    actor_id uuid NOT NULL REFERENCES users(id),
    operation_id text NOT NULL CHECK (length(operation_id) BETWEEN 1 AND 300),
    request_sha256 text NOT NULL,
    manifest_ref jsonb NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (org_id, owner_id, operation_id),
    UNIQUE (org_id, owner_id, sequence),
    FOREIGN KEY (org_id, owner_id) REFERENCES memory_heads(org_id, owner_id)
);

-- Derived from the head manifest and rebuilt from it; never the authority for content.
CREATE TABLE memory_fact_index (
    org_id uuid NOT NULL,
    owner_id uuid NOT NULL,
    fact_id uuid NOT NULL,
    version bigint NOT NULL CHECK (version >= 1),
    origin text NOT NULL CHECK (origin IN ('explicit', 'inferred', 'migrated')),
    protected boolean NOT NULL,
    digest text NOT NULL,
    object_ref jsonb NOT NULL,
    title text NOT NULL,
    search tsvector NOT NULL,
    valid_until date,
    updated_at timestamptz NOT NULL,
    PRIMARY KEY (org_id, owner_id, fact_id),
    FOREIGN KEY (org_id, owner_id) REFERENCES memory_heads(org_id, owner_id)
);

-- Forgotten facts: hashes and evidence identities only, never the forgotten words.
CREATE TABLE memory_suppressions (
    id uuid PRIMARY KEY,
    org_id uuid NOT NULL,
    owner_id uuid NOT NULL,
    fact_id uuid,
    digest text,
    word_hashes text[] NOT NULL DEFAULT '{}',
    evidence_refs text[] NOT NULL DEFAULT '{}',
    legacy_key_digest text,
    forgotten_by uuid NOT NULL REFERENCES users(id),
    forget_operation text NOT NULL,
    forgotten_at timestamptz NOT NULL DEFAULT now(),
    restored_at timestamptz,
    restored_by uuid REFERENCES users(id),
    restore_operation text,
    FOREIGN KEY (org_id, owner_id) REFERENCES memory_heads(org_id, owner_id)
);
CREATE INDEX memory_suppressions_owner ON memory_suppressions (org_id, owner_id) WHERE restored_at IS NULL;

CREATE TABLE memory_dream_owners (
    org_id uuid NOT NULL REFERENCES organizations(id),
    owner_id uuid NOT NULL REFERENCES users(id),
    enabled boolean NOT NULL DEFAULT false,
    next_due_at timestamptz NOT NULL DEFAULT now(),
    requested_at timestamptz,
    last_run_at timestamptz,
    capture_failures bigint NOT NULL DEFAULT 0,
    dropped bigint NOT NULL DEFAULT 0,
    expired bigint NOT NULL DEFAULT 0,
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, owner_id)
);

CREATE TABLE memory_evidence (
    id uuid PRIMARY KEY,
    org_id uuid NOT NULL,
    owner_id uuid NOT NULL,
    source_kind text NOT NULL DEFAULT 'human_message' CHECK (source_kind IN ('human_message')),
    conversation_id uuid NOT NULL,
    source_operation_id text NOT NULL,
    excerpt text CHECK (excerpt IS NULL OR length(excerpt) <= 2000),
    digest text NOT NULL,
    captured_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL,
    state text NOT NULL DEFAULT 'pending' CHECK (state IN ('pending', 'claimed', 'settled', 'expired', 'dropped', 'revoked', 'failed')),
    run_id uuid,
    attempts bigint NOT NULL DEFAULT 0,
    outcome text,
    UNIQUE (org_id, owner_id, conversation_id, source_operation_id),
    FOREIGN KEY (org_id, owner_id) REFERENCES memory_dream_owners(org_id, owner_id)
);
CREATE INDEX memory_evidence_pending ON memory_evidence (org_id, owner_id, captured_at) WHERE state = 'pending';
CREATE INDEX memory_evidence_run ON memory_evidence (run_id) WHERE run_id IS NOT NULL;

CREATE TABLE memory_dream_runs (
    id uuid PRIMARY KEY,
    org_id uuid NOT NULL,
    owner_id uuid NOT NULL,
    trigger text NOT NULL CHECK (trigger IN ('scheduled', 'manual')),
    state text NOT NULL CHECK (state IN ('proposing', 'applied', 'no_change', 'rejected', 'stale', 'expired', 'failed')),
    lease_until timestamptz NOT NULL,
    snapshot_revision uuid,
    snapshot_sequence bigint NOT NULL,
    suppression_sequence bigint NOT NULL,
    evidence_ids uuid[] NOT NULL,
    conversation_id uuid,
    dispatch_operation text,
    proposal_sha256 text,
    outcome jsonb,
    error text,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    FOREIGN KEY (org_id, owner_id) REFERENCES memory_dream_owners(org_id, owner_id)
);
CREATE UNIQUE INDEX memory_dream_runs_one_active ON memory_dream_runs (org_id, owner_id) WHERE state = 'proposing';
CREATE INDEX memory_dream_runs_owner ON memory_dream_runs (org_id, owner_id, created_at);

CREATE TABLE memory_lesson_offers (
    id uuid PRIMARY KEY,
    org_id uuid NOT NULL,
    owner_id uuid NOT NULL,
    run_id uuid NOT NULL REFERENCES memory_dream_runs(id),
    digest text NOT NULL,
    title text NOT NULL CHECK (length(title) BETWEEN 1 AND 200),
    body text NOT NULL CHECK (length(body) <= 4000),
    applies_to text[] NOT NULL DEFAULT '{}',
    evidence_ids uuid[] NOT NULL,
    state text NOT NULL DEFAULT 'offered' CHECK (state IN ('offered', 'shared', 'declined')),
    project_id uuid,
    document_id uuid,
    revision uuid,
    created_at timestamptz NOT NULL DEFAULT now(),
    decided_at timestamptz,
    UNIQUE (org_id, owner_id, digest)
);
