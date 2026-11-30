-- One overlap check runs when a thread opens and when a session joins one (decision 144ffc24).
--
-- The first time two threads are found to overlap, each gets one 'overlap' entry addressed to
-- the owners and the members whose sessions joined either thread. Every existing row has an
-- earlier kind, so the wider check is added NOT VALID and holds for them.
ALTER TABLE thread_activity DROP CONSTRAINT thread_activity_kind_check;
ALTER TABLE thread_activity ADD CONSTRAINT thread_activity_kind_check CHECK (kind IN (
    'joined', 'participant_added', 'participant_removed', 'message', 'comment', 'revision',
    'review_requested', 'review_withdrawn', 'shared', 'proposal', 'decision', 'change', 'outcome', 'media', 'picked_up',
    'nudge', 'idle', 'overlap'
)) NOT VALID;
