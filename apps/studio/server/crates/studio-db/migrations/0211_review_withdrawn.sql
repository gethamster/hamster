-- Taking a named reviewer off a change is its own conversation entry, so the approval
-- card sent to them can close. Every existing row has an earlier kind, so the wider
-- check is added NOT VALID and holds for them.
ALTER TABLE thread_activity DROP CONSTRAINT thread_activity_kind_check;
ALTER TABLE thread_activity ADD CONSTRAINT thread_activity_kind_check CHECK (kind IN (
    'joined', 'participant_added', 'participant_removed', 'message', 'comment', 'revision',
    'review_requested', 'review_withdrawn', 'shared', 'proposal', 'decision', 'change',
    'outcome', 'media', 'picked_up'
)) NOT VALID;
