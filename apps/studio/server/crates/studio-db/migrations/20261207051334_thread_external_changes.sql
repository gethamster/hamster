-- A pull request or merge request on an external Git host that a member adopted as a change
-- on a thread (decision "Local sessions adopt GitHub pull requests as thread changes via MCP").
-- It is a link only: which change, on which thread, who raised it and how they described it.
-- The change's state is always read from its host. merged_at is the one recorded fact: when
-- Studio saw it merged, which is what completes its thread.
-- provider, external_repository_id and external_change_id are opaque text (a numeric id, a
-- UUID or workspace/slug), so another host needs no migration. Phase 1 writes 'github' only.
--
-- Locks: a new table and its indexes lock nothing that exists. studio_db::migrate runs every
-- migration under its 10 s session lock_timeout.
CREATE TABLE thread_external_changes (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    project_id uuid NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    thread_id uuid NOT NULL REFERENCES resources(id) ON DELETE CASCADE,
    provider text NOT NULL CHECK (char_length(provider) BETWEEN 1 AND 32),
    external_repository_id text NOT NULL CHECK (char_length(external_repository_id) BETWEEN 1 AND 256),
    external_change_id text NOT NULL CHECK (char_length(external_change_id) BETWEEN 1 AND 64),
    raised_by uuid NOT NULL,
    description text CHECK (char_length(description) <= 1000),
    operation_id uuid NOT NULL UNIQUE,
    merged_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (project_id, provider, external_repository_id, external_change_id)
);

CREATE INDEX thread_external_changes_thread ON thread_external_changes (thread_id);
