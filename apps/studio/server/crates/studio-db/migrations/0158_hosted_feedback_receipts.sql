-- The new event kind has no rows yet; build atomically with the migration.
-- squawk-ignore require-concurrent-index-creation
CREATE UNIQUE INDEX intelligence_hosted_feedback_identity
    ON intelligence_events (operation_id)
    WHERE producer = 'studio:feedback.tools' AND kind = 'feedback.tool.reported' AND thread_key IS NOT NULL;
