-- A thread carries its conversation (decision "A thread carries its conversation", v2).
--
-- thread_activity: one attributed entry per thing that happened around a thread: a member
-- joined, was added or removed, a teammate message named the thread, a comment on a proposal
-- or a change, a proposal's revision, a review request, a proposal put on the thread, a
-- decision, a change raised, merged or rejected, the delivery's outcome, or an image or video
-- added to the thread. `thread_id` names the thread; an entry about a document on no thread yet
-- has none, and shows on the thread the document is later put on.
-- `addressed` are the members the entry is for (a message's recipients, named deciders, a named
-- reviewer): they hear of it even when they do not follow the thread. `operation_id` makes a
-- write apply once per actor.
CREATE TABLE thread_activity (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    org_id uuid NOT NULL,
    project_id uuid,
    thread_id uuid REFERENCES resources(id) ON DELETE CASCADE,
    actor_id uuid REFERENCES users(id) ON DELETE SET NULL,
    kind text NOT NULL CHECK (kind IN (
        'joined', 'participant_added', 'participant_removed', 'message', 'comment', 'revision',
        'review_requested', 'proposal', 'decision', 'change', 'outcome', 'media'
    )),
    subject_kind text CHECK (subject_kind IN ('document', 'change', 'message', 'member')),
    subject_id text CHECK (char_length(subject_id) BETWEEN 1 AND 200),
    addressed uuid[] NOT NULL DEFAULT '{}',
    body text CHECK (char_length(body) BETWEEN 1 AND 4000),
    data jsonb NOT NULL DEFAULT '{}',
    operation_id text NOT NULL CHECK (char_length(operation_id) BETWEEN 1 AND 200),
    created_at timestamptz NOT NULL DEFAULT now(),
    CHECK (thread_id IS NOT NULL OR subject_kind = 'document'),
    CHECK ((subject_kind IS NULL) = (subject_id IS NULL))
);

-- One write per actor and key (an entry the system records has no actor and a unique key).
-- squawk-ignore require-concurrent-index-creation
CREATE UNIQUE INDEX thread_activity_operation ON thread_activity (org_id, operation_id);
-- A thread's timeline and its subscribers' events, newest last.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX thread_activity_thread ON thread_activity (thread_id, created_at) WHERE thread_id IS NOT NULL;
-- A document's or change's discussion.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX thread_activity_subject ON thread_activity (subject_kind, subject_id, created_at) WHERE subject_id IS NOT NULL;
-- The event sweep reads entries newer than a subscription's cursor.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX thread_activity_recent ON thread_activity (org_id, created_at);

-- Who follows a thread. A member is subscribed by acting on it (starting, joining, being added,
-- posting, commenting, raising a change, being named a decider or reviewer, or being addressed).
-- `subscribed = false` records an explicit unsubscribe or a removal: automatic subscription
-- does not undo it; joining again or subscribing does.
CREATE TABLE thread_subscriptions (
    thread_id uuid NOT NULL REFERENCES resources(id) ON DELETE CASCADE,
    member_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    org_id uuid NOT NULL,
    subscribed boolean NOT NULL DEFAULT true,
    reason text NOT NULL CHECK (char_length(reason) BETWEEN 1 AND 40),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (thread_id, member_id)
);

-- A member's subscriptions, for the event sweep.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX thread_subscriptions_member ON thread_subscriptions (member_id, thread_id) WHERE subscribed;

-- A teammate message may name the thread it is about; its replies carry the same thread. A
-- message on a thread may carry media already on that thread: each reader gets their own links.
ALTER TABLE team_messages ADD COLUMN thread_id uuid;
ALTER TABLE team_messages ADD COLUMN media_ids uuid[];
-- team_messages is small; the build holds its writes once, briefly, in the migration.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX team_messages_thread ON team_messages (thread_id, created_at) WHERE thread_id IS NOT NULL;

-- Subscriptions may name thread.activity. Existing rows name only the earlier events, so the
-- widened check holds for them; NOT VALID skips the table scan.
ALTER TABLE mcp_event_subscriptions DROP CONSTRAINT mcp_event_subscriptions_event_check;
ALTER TABLE mcp_event_subscriptions
    ADD CONSTRAINT mcp_event_subscriptions_event_check
    CHECK (event IN ('discovery.updated', 'thread.updated', 'decision.requested', 'setup.updated', 'message.updated', 'thread.activity')) NOT VALID;
