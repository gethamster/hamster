-- Product vocabulary (ADR 0012): the project's own names for its concepts, learned
-- and reviewed automatically by project-mode dreaming, with every change undoable.
-- Terms themselves are OKF knowledge files; these tables hold receipts, evidence,
-- suppressions, runs and scheduling, never term content.

-- The principal recorded on automatic vocabulary acceptance receipts. It cannot
-- sign in: it has no identity subject and is inactive.
INSERT INTO users (id, name, active)
VALUES ('5b5f0000-0000-4000-8000-00000000000a', 'System vocabulary', false)
ON CONFLICT (id) DO NOTHING;

-- One row per project: the operator pause, capture switch, schedule and counters.
CREATE TABLE vocabulary_settings (
    project_id uuid PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
    org_id uuid NOT NULL REFERENCES organizations(id),
    paused boolean NOT NULL DEFAULT false,
    capture boolean NOT NULL DEFAULT true,
    next_due_at timestamptz NOT NULL DEFAULT now(),
    review_due_at timestamptz NOT NULL DEFAULT now(),
    last_run_at timestamptz,
    bootstrap jsonb NOT NULL DEFAULT '{}',
    capture_failures bigint NOT NULL DEFAULT 0,
    dropped bigint NOT NULL DEFAULT 0,
    expired bigint NOT NULL DEFAULT 0,
    updated_by uuid REFERENCES users(id),
    updated_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX vocabulary_settings_due ON vocabulary_settings (next_due_at) WHERE NOT paused;

-- A receipt for one inventory Studio computed from source it fetched itself. The
-- inventory is a digest-verified object; this row never holds its content.
CREATE TABLE vocabulary_inventories (
    project_id uuid NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    repo text NOT NULL CHECK (length(repo) BETWEEN 1 AND 256),
    commit_id text NOT NULL CHECK (length(commit_id) BETWEEN 1 AND 128),
    object_ref jsonb NOT NULL,
    sha256 text NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    anchors bigint NOT NULL CHECK (anchors >= 0),
    incomplete text[] NOT NULL DEFAULT '{}',
    scanned_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (project_id, repo, commit_id)
);
CREATE INDEX vocabulary_inventories_latest ON vocabulary_inventories (project_id, repo, scanned_at DESC);

-- What vocabulary learning reads. Private sources are cited only by reference;
-- excerpts are cleared once an item is settled, expired or revoked.
CREATE TABLE vocabulary_evidence (
    id uuid PRIMARY KEY,
    org_id uuid NOT NULL REFERENCES organizations(id),
    project_id uuid NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    source text NOT NULL CHECK (source IN ('thread', 'personal', 'inventory', 'knowledge', 'question', 'delivery', 'correction')),
    reference text NOT NULL CHECK (length(reference) BETWEEN 1 AND 512),
    private boolean NOT NULL DEFAULT false,
    author_id uuid REFERENCES users(id),
    excerpt text CHECK (excerpt IS NULL OR length(excerpt) <= 4000),
    digest text NOT NULL,
    state text NOT NULL DEFAULT 'pending' CHECK (state IN ('pending', 'claimed', 'settled', 'expired', 'revoked', 'held')),
    run_id uuid,
    attempts bigint NOT NULL DEFAULT 0,
    captured_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL,
    UNIQUE (project_id, reference)
);
CREATE INDEX vocabulary_evidence_pending ON vocabulary_evidence (project_id, captured_at) WHERE state = 'pending';
CREATE INDEX vocabulary_evidence_run ON vocabulary_evidence (run_id) WHERE run_id IS NOT NULL;

-- Wording a person undid, declared not a term, or corrected: never learned again
-- from the same evidence or as a near paraphrase.
CREATE TABLE vocabulary_suppressions (
    id uuid PRIMARY KEY,
    org_id uuid NOT NULL REFERENCES organizations(id),
    project_id uuid NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    term_id uuid,
    reason text NOT NULL CHECK (reason IN ('undo', 'not_a_term', 'correct')),
    digest text NOT NULL,
    word_hashes text[] NOT NULL DEFAULT '{}',
    evidence_refs text[] NOT NULL DEFAULT '{}',
    actor_id uuid NOT NULL REFERENCES users(id),
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX vocabulary_suppressions_project ON vocabulary_suppressions (project_id, created_at);

-- The "Vocabulary changed" feed: every applied change, what it replaced, and
-- whether a person undid it.
CREATE TABLE vocabulary_changes (
    id uuid PRIMARY KEY,
    org_id uuid NOT NULL REFERENCES organizations(id),
    project_id uuid NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    run_id uuid,
    term_id uuid NOT NULL,
    operation text NOT NULL CHECK (operation IN ('create', 'revise', 'merge', 'retire', 'drop_anchor', 'resolve_clash', 'correct', 'seed', 'undo', 'not_a_term')),
    origin text NOT NULL CHECK (origin IN ('seed', 'learned', 'human')),
    summary jsonb NOT NULL,
    evidence_refs text[] NOT NULL DEFAULT '{}',
    before_revision uuid,
    revision uuid NOT NULL,
    actor_id uuid NOT NULL REFERENCES users(id),
    undone_at timestamptz,
    undone_by uuid REFERENCES users(id),
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX vocabulary_changes_feed ON vocabulary_changes (project_id, created_at DESC);

-- Project-mode dreaming runs. The run engine is shared with private dreaming
-- (claim, lease, dispatch, whole-batch verify, atomic apply); its runs are kept apart
-- from owner runs so neither subject's limits or queries see the other's.
CREATE TABLE vocabulary_runs (
    id uuid PRIMARY KEY,
    org_id uuid NOT NULL REFERENCES organizations(id),
    project_id uuid NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    mode text NOT NULL CHECK (mode IN ('learn', 'review', 'bootstrap')),
    area text,
    state text NOT NULL CHECK (state IN ('proposing', 'applied', 'no_change', 'rejected', 'stale', 'expired', 'failed')),
    lease_until timestamptz NOT NULL,
    snapshot_revision uuid,
    inventory jsonb NOT NULL DEFAULT '[]',
    suppression_count bigint NOT NULL DEFAULT 0,
    evidence_ids uuid[] NOT NULL DEFAULT '{}',
    review_ids uuid[] NOT NULL DEFAULT '{}',
    conversation_id uuid,
    dispatch_operation text,
    proposal_sha256 text,
    outcome jsonb,
    error text,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX vocabulary_runs_one_active ON vocabulary_runs (project_id) WHERE state = 'proposing';
CREATE INDEX vocabulary_runs_project ON vocabulary_runs (project_id, created_at DESC);

-- Brief, criteria and plan are retired artifact types (07 C1); stored rows read as documents.
UPDATE workspace_artifacts SET kind = 'document' WHERE kind IN ('brief', 'criteria', 'plan');
