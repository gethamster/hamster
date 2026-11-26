-- A document shared with a teammate (the Share button, `create knowledge/<documentId>/shares`)
-- is a thread conversation entry of kind 'shared' when the document is not a proposal; sharing a
-- proposal stays a 'review_requested' entry. Every existing row has one of the earlier kinds, so
-- the wider check is added NOT VALID and holds for them.
ALTER TABLE thread_activity DROP CONSTRAINT thread_activity_kind_check;
ALTER TABLE thread_activity ADD CONSTRAINT thread_activity_kind_check CHECK (kind IN (
    'joined', 'participant_added', 'participant_removed', 'message', 'comment', 'revision',
    'review_requested', 'shared', 'proposal', 'decision', 'change', 'outcome', 'media'
)) NOT VALID;
