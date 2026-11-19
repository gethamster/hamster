-- The new event kind has no rows yet; build atomically with the migration.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX intelligence_hosted_feedback_admission
    ON intelligence_events (created_at)
    INCLUDE (thread_key)
    WHERE producer = 'studio:feedback.tools' AND kind = 'feedback.tool.reported' AND thread_key IS NOT NULL;
