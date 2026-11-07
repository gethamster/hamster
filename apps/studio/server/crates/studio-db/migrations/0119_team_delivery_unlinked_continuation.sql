-- Recovery continuations from before migration 0117 that name no recovery yet. Studio
-- links them after it starts (`team_work::link_continuations`), and on every later
-- start checks this index for any it can still link, so the check reads only these
-- rows. The migration that VALIDATEs team_deliveries_recovery_fkey drops it.
--
-- Built inside the migration transaction. The build blocks writes to team_deliveries
-- only for one scan of it: a million rows of 300-byte messages build in about 0.15s.
-- A lock timeout rolls the whole migration back with nothing built or recorded, so
-- `studio migrate` can run again. This file first shipped as a concurrent build, which
-- on a lock timeout while it waited for open transactions left an invalid index that
-- failed every later run. A database that recorded 0119 never runs this file again, so
-- the DROP only meets an index that build left behind unrecorded.
-- squawk-ignore require-concurrent-index-deletion
DROP INDEX IF EXISTS team_delivery_unlinked_continuation;
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX team_delivery_unlinked_continuation
    ON team_deliveries (thread_id)
    WHERE recovery_generation IS NULL AND origin_actor_id IS NULL AND operation_id LIKE 'replacement:%';
