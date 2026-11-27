-- Nudges and idle notices reach people through the thread conversation (scope "Nudges and idle
-- notices reach people through the thread conversation, and waits ask people who can act").
--
-- A nudge is a 'nudge' entry addressed to the person nudged; an idle notice is an 'idle' entry
-- addressed to the thread's creator. Every existing row has an earlier kind, so the wider check
-- is added NOT VALID and holds for them.
ALTER TABLE thread_activity DROP CONSTRAINT thread_activity_kind_check;
ALTER TABLE thread_activity ADD CONSTRAINT thread_activity_kind_check CHECK (kind IN (
    'joined', 'participant_added', 'participant_removed', 'message', 'comment', 'revision',
    'review_requested', 'review_withdrawn', 'shared', 'proposal', 'decision', 'change', 'outcome', 'media', 'picked_up',
    'nudge', 'idle'
)) NOT VALID;
