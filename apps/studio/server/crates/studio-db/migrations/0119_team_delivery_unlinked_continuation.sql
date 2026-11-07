-- no-transaction
-- Recovery continuations from before migration 0117 that name no recovery yet. Studio
-- links them after it starts (`team_work::link_continuations`), and on every later
-- start checks this index for any it can still link, so the check reads only these
-- rows. The migration that VALIDATEs team_deliveries_recovery_fkey drops it. No IF NOT
-- EXISTS: a failed concurrent build leaves an invalid index, which a retry must refuse
-- rather than record as built.
CREATE INDEX CONCURRENTLY team_delivery_unlinked_continuation
    ON team_deliveries (thread_id)
    WHERE recovery_generation IS NULL AND origin_actor_id IS NULL AND operation_id LIKE 'replacement:%';
