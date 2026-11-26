-- Agents mark the thread comments they act on (decision "An agent that acts on a thread comment
-- or teammate message marks it Picked up by that agent").
--
-- A pickup is a conversation entry of kind 'picked_up' about the comment or message it picks up
-- (subject kind 'entry'), naming the agent in its data; it has no body. Every existing row has an
-- earlier kind and subject kind, so the wider checks are added NOT VALID and hold for them.
ALTER TABLE thread_activity DROP CONSTRAINT thread_activity_kind_check;
ALTER TABLE thread_activity ADD CONSTRAINT thread_activity_kind_check CHECK (kind IN (
    'joined', 'participant_added', 'participant_removed', 'message', 'comment', 'revision',
    'review_requested', 'shared', 'proposal', 'decision', 'change', 'outcome', 'media', 'picked_up'
)) NOT VALID;
ALTER TABLE thread_activity DROP CONSTRAINT thread_activity_subject_kind_check;
ALTER TABLE thread_activity ADD CONSTRAINT thread_activity_subject_kind_check
    CHECK (subject_kind IN ('document', 'change', 'message', 'member', 'entry')) NOT VALID;
