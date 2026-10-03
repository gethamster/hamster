CREATE TABLE workspace_threads (
    id UUID PRIMARY KEY REFERENCES resources(id),
    thread_kind TEXT NOT NULL CHECK(thread_kind IN ('goal','initiative','work')),
    title TEXT NOT NULL,
    brief TEXT NOT NULL,
    phase TEXT NOT NULL DEFAULT 'discovery',
    revision INTEGER NOT NULL DEFAULT 0,
    run_id TEXT,
    release_policy TEXT NOT NULL DEFAULT 'auto' CHECK(release_policy IN ('auto','hold','manual')),
    build_config JSONB NOT NULL DEFAULT '{}'
);
CREATE TABLE workspace_thread_members (
    thread_id UUID NOT NULL REFERENCES workspace_threads(id),
    user_id UUID NOT NULL REFERENCES users(id),
    role TEXT NOT NULL CHECK(role IN ('owner','reviewer','member')),
    PRIMARY KEY(thread_id,user_id)
);
CREATE TABLE workspace_thread_parents (
    child_id UUID NOT NULL REFERENCES workspace_threads(id),
    parent_id UUID NOT NULL REFERENCES workspace_threads(id),
    PRIMARY KEY(child_id,parent_id),
    CHECK(child_id<>parent_id)
);
CREATE INDEX workspace_thread_parents_parent ON workspace_thread_parents(parent_id,child_id);
CREATE TABLE workspace_links (
    id UUID PRIMARY KEY,
    thread_id UUID NOT NULL REFERENCES workspace_threads(id),
    label TEXT NOT NULL,
    url TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE TABLE workspace_messages (
    id UUID PRIMARY KEY,
    thread_id UUID NOT NULL REFERENCES workspace_threads(id),
    author_id UUID NOT NULL REFERENCES users(id),
    text TEXT NOT NULL,
    operation_id TEXT NOT NULL,
    context_id UUID,
    provenance JSONB NOT NULL DEFAULT '{}',
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE(thread_id,author_id,operation_id)
);
CREATE INDEX workspace_messages_thread ON workspace_messages(thread_id,created_at,id);
CREATE TABLE workspace_discussions (
    id UUID PRIMARY KEY REFERENCES resources(id),
    thread_id UUID NOT NULL REFERENCES workspace_threads(id),
    title TEXT NOT NULL,
    handoff TEXT NOT NULL DEFAULT '',
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE TABLE workspace_artifacts (
    document_id UUID PRIMARY KEY REFERENCES resources(id),
    thread_id UUID NOT NULL REFERENCES workspace_threads(id),
    kind TEXT NOT NULL DEFAULT 'document',
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX workspace_artifacts_thread ON workspace_artifacts(thread_id,created_at,document_id);
CREATE TABLE workspace_pins (
    user_id UUID NOT NULL REFERENCES users(id),
    resource_id UUID NOT NULL REFERENCES resources(id),
    thread_id UUID NOT NULL REFERENCES workspace_threads(id),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY(user_id,resource_id)
);
CREATE TABLE workspace_reviews (
    id UUID PRIMARY KEY,
    thread_id UUID NOT NULL REFERENCES workspace_threads(id),
    document_id UUID NOT NULL REFERENCES resources(id),
    checkpoint_id UUID NOT NULL,
    document_version BIGINT NOT NULL,
    reviewer_id UUID NOT NULL REFERENCES users(id),
    requested_by UUID NOT NULL REFERENCES users(id),
    status TEXT NOT NULL DEFAULT 'pending' CHECK(status IN ('pending','approved','changes_requested','withdrawn','cancelled')),
    comment TEXT NOT NULL DEFAULT '',
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    decided_at TIMESTAMPTZ
);
CREATE INDEX workspace_reviews_document ON workspace_reviews(document_id,document_version,created_at);
CREATE TABLE workspace_questions (
    id UUID PRIMARY KEY,
    thread_id UUID NOT NULL REFERENCES workspace_threads(id),
    backend_id TEXT,
    version_id TEXT,
    text TEXT NOT NULL,
    assignee_id UUID REFERENCES users(id),
    answer TEXT,
    status TEXT NOT NULL DEFAULT 'open',
    evidence JSONB NOT NULL DEFAULT '{}',
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    answered_at TIMESTAMPTZ
);
