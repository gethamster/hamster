-- Project snapshot trials and the repositories each snapshot was built from.
--
-- A trial builds and checks a project's snapshot from one repository at an exact
-- commit, optionally with an uploaded recipe in place of that repository's
-- .system/sandbox.Dockerfile. It is never pushed or served and never changes
-- project_snapshots. At most one trial per project is requested or building.
CREATE TABLE project_snapshot_trials (
 id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
 project_id UUID NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
 runtime TEXT NOT NULL CHECK (runtime IN ('standard','docker')),
 -- The binding's repository ID (an Our Git connection UUID or a GitHub
 -- repository ID); NULL only when the project's one repository is meant.
 repository_id TEXT CHECK (length(repository_id) BETWEEN 1 AND 64),
 source_commit TEXT NOT NULL CHECK (source_commit ~ '^([0-9a-f]{40}|[0-9a-f]{64})$'),
 recipe_source TEXT NOT NULL CHECK (recipe_source IN ('repo','upload')),
 recipe_sha256 TEXT CHECK (recipe_sha256 ~ '^[0-9a-f]{64}$'),
 recipe BYTEA CHECK (octet_length(recipe) <= 65536),
 status TEXT NOT NULL DEFAULT 'requested' CHECK (status IN ('requested','building','passed','failed')),
 log_tail TEXT CHECK (length(log_tail) <= 16384),
 sources JSONB CHECK (jsonb_typeof(sources) = 'array'),
 -- The member who asked, or the actor of the Delivery thread that asked.
 requested_by UUID REFERENCES users(id) ON DELETE SET NULL,
 thread_id UUID REFERENCES team_work(thread_id) ON DELETE SET NULL,
 requested_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 started_at TIMESTAMPTZ,
 -- Claims so far; a trial whose leases keep expiring stops being claimed.
 attempts INTEGER NOT NULL DEFAULT 0,
 finished_at TIMESTAMPTZ,
 CONSTRAINT project_snapshot_trials_recipe CHECK (
  (recipe_source = 'upload') = (recipe IS NOT NULL)
  AND (recipe IS NULL OR recipe_sha256 IS NOT NULL)
 )
);
CREATE UNIQUE INDEX project_snapshot_trials_active ON project_snapshot_trials(project_id) WHERE status IN ('requested','building');
CREATE INDEX project_snapshot_trials_project ON project_snapshot_trials(project_id, requested_at);

-- build_sources and current_sources: [{repositoryId, fullName, provider, commit,
-- recipe, recipeSha256}] in the order the snapshot stages ran, for the latest
-- build and the current snapshot. build_image and build_base_image: a running
-- build's candidate (<snapshot repository>/candidate@sha256:...), which the owner
-- checks on the target runtime before pushing it to the served repository;
-- access never serves it to a thread.
ALTER TABLE project_snapshots
 ADD COLUMN build_sources JSONB CHECK (jsonb_typeof(build_sources) = 'array'),
 ADD COLUMN current_sources JSONB CHECK (jsonb_typeof(current_sources) = 'array'),
 ADD COLUMN build_image TEXT CHECK (length(build_image) <= 512),
 ADD COLUMN build_base_image TEXT CHECK (length(build_base_image) <= 512);
