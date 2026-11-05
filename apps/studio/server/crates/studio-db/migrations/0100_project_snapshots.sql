-- Studio's record of each project's sandbox snapshot per sandbox runtime.
-- current_* is the last ready snapshot, which threads use; build_* is the latest
-- build request or attempt, which never replaces current_* until it is ready.
CREATE TABLE project_snapshots (
 project_id UUID NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
 runtime TEXT NOT NULL CHECK (runtime IN ('standard','docker')),
 current_image TEXT CHECK (length(current_image) <= 512),
 current_base_image TEXT CHECK (length(current_base_image) <= 512),
 current_fingerprint TEXT,
 current_source_commit TEXT,
 current_ready_at TIMESTAMPTZ,
 build_status TEXT NOT NULL CHECK (build_status IN ('requested','building','ready','failed')),
 build_trigger TEXT NOT NULL CHECK (build_trigger IN ('manual','source','base')),
 build_requested_by UUID REFERENCES users(id) ON DELETE SET NULL,
 build_requested_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 build_fingerprint TEXT,
 build_source_commit TEXT,
 build_log_tail TEXT CHECK (length(build_log_tail) <= 16384),
 build_started_at TIMESTAMPTZ,
 build_finished_at TIMESTAMPTZ,
 updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 PRIMARY KEY (project_id, runtime),
 CONSTRAINT project_snapshots_current_complete CHECK (
  (current_image IS NULL) = (current_base_image IS NULL)
  AND (current_image IS NULL) = (current_fingerprint IS NULL)
  AND (current_image IS NULL) = (current_source_commit IS NULL)
  AND (current_image IS NULL) = (current_ready_at IS NULL)
 )
);
CREATE INDEX project_snapshots_requested ON project_snapshots(build_requested_at) WHERE build_status = 'requested';
