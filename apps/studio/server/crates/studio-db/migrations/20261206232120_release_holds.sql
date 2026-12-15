-- Thread holds on a release, track or rollout (decision "Agents help each other's threads",
-- phase 1, items 5-6; the record is contracts/v1/release-hold.schema.json).
--
-- A member places a hold from the thread it affects. It names one target of the Releases
-- scope (tenant and project) the thread's project owns, and ends when its cause resolves,
-- when someone lifts it, or at expires_at, a backstop bounded by Studio's settings. Trusted
-- release controllers read the holds in force through Studio's managed-releases route.
-- Every place, renew and lift is also a 'hold' entry on the thread, so it is audited there.
--
-- Locks: the new table and its indexes lock nothing that exists. The constraint swap takes an
-- exclusive lock on thread_activity only for the swap itself: the wider check is added NOT
-- VALID, so nothing scans the table, and studio_db::migrate runs every migration under its
-- 10 s session lock_timeout, so a long transaction on the table makes this step fail and roll
-- back instead of queueing writers behind it.
CREATE TABLE release_holds (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    org_id uuid NOT NULL,
    project_id uuid NOT NULL,
    thread_id uuid NOT NULL,
    backend_tenant_id text NOT NULL CHECK (char_length(backend_tenant_id) BETWEEN 1 AND 128),
    backend_project_id text NOT NULL CHECK (char_length(backend_project_id) BETWEEN 1 AND 128),
    target jsonb NOT NULL CHECK (target->>'kind' IN ('track', 'release', 'rollout')),
    cause jsonb NOT NULL CHECK (cause->>'kind' IN ('thread', 'check')),
    holder_id uuid NOT NULL,
    reason text NOT NULL CHECK (char_length(reason) BETWEEN 1 AND 1000),
    placed_at timestamptz NOT NULL DEFAULT now(),
    renewed_at timestamptz,
    expires_at timestamptz NOT NULL,
    ended_at timestamptz,
    ended_by uuid,
    end_reason text CHECK (end_reason IN ('lifted', 'resolved', 'expired')),
    operation_id text NOT NULL UNIQUE CHECK (char_length(operation_id) BETWEEN 1 AND 300),
    CHECK ((ended_at IS NULL) = (end_reason IS NULL))
);

-- The controller read: one Releases scope's holds in force.
CREATE INDEX release_holds_in_force ON release_holds (backend_tenant_id, backend_project_id)
    WHERE ended_at IS NULL;
CREATE INDEX release_holds_thread ON release_holds (thread_id);

-- The thread entry each place, renew, lift and end records. Every existing row has an earlier
-- kind, so the wider check is added NOT VALID and holds for them.
ALTER TABLE thread_activity DROP CONSTRAINT thread_activity_kind_check;
ALTER TABLE thread_activity ADD CONSTRAINT thread_activity_kind_check CHECK (kind IN (
    'joined', 'participant_added', 'participant_removed', 'message', 'comment', 'revision',
    'review_requested', 'review_withdrawn', 'shared', 'proposal', 'decision', 'change', 'outcome', 'media', 'picked_up',
    'nudge', 'idle', 'overlap', 'hold'
)) NOT VALID;
