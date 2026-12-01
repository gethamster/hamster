-- How each lesson did on each thread (accepted note "What Hamster OSS can take from AgentRun",
-- item L1, and its decision proposal "Studio measures each lesson per thread"). One row per
-- lesson, thread and event, with when it first and last happened and how many times:
--
--   served  binding   a delivery was bound to the lesson (placed in its sandbox and task)
--           guidance  a local session read the thread's guidance over MCP and got the lesson
--   opened  delivery  the delivery sandbox opened the lesson's file or fetched it on demand
--           local     the member whose local session was served it read the lesson over MCP
--   cited   thread    a comment, message or change description on the thread named the lesson
--
-- How the thread's work ended is read from what Studio already keeps for it (changes,
-- deliveries, retries), not copied here. Rows live as long as their thread: there is no age
-- sweep, unlike the 90-day delivery fetch log. actor_id is the member a local row was
-- recorded for, so a later local read of the lesson finds the thread it was served on.
CREATE TABLE thread_lesson_uses (
    thread_id uuid NOT NULL REFERENCES workspace_threads(id) ON DELETE CASCADE,
    project_id uuid NOT NULL,
    document_id uuid NOT NULL,
    kind text NOT NULL,
    via text NOT NULL,
    path text NOT NULL DEFAULT '' CHECK (char_length(path) <= 512),
    title text NOT NULL DEFAULT '' CHECK (char_length(title) <= 500),
    actor_id uuid,
    times bigint NOT NULL DEFAULT 1 CHECK (times > 0),
    first_at timestamptz NOT NULL DEFAULT now(),
    last_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (thread_id, document_id, kind, via),
    CHECK (
        (kind = 'served' AND via IN ('binding', 'guidance'))
        OR (kind = 'opened' AND via IN ('delivery', 'local'))
        OR (kind = 'cited' AND via = 'thread')
    )
);

CREATE INDEX thread_lesson_uses_document ON thread_lesson_uses (project_id, document_id);
CREATE INDEX thread_lesson_uses_local ON thread_lesson_uses (actor_id, document_id, last_at)
    WHERE actor_id IS NOT NULL;
