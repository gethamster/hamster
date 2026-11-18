-- The new outbox has no rows yet; build atomically with the migration.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX intelligence_hosted_feedback_pending
    ON intelligence_events (thread_key, created_at, id)
    WHERE producer = 'studio:hosted-tool-feedback' AND kind = 'hosted-tool-feedback.send'
      AND direction = 'outbox' AND state IN ('queued', 'leased');
