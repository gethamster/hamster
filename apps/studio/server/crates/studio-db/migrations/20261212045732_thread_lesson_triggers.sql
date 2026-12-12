-- Just-in-time triggered lesson serves and post-trigger command recoveries per thread
-- (decision 7fa5b838, "Serve lessons just in time from a compact trigger index"). Additive
-- companion to thread_lesson_uses so older Studios can roll back safely while keeping
-- front-loaded binding/guidance rows untouched:
--
--   served     trigger:error  a hook injected the lesson after a failing command or error
--              trigger:path   a hook injected the lesson when editing an unseen code area
--   recovered  delivery       a failing command passed within 2 runs in a delivery sandbox
--              local          a failing command passed within 2 runs in a local session
CREATE TABLE thread_lesson_triggers (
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
        (kind = 'served' AND via IN ('trigger:error', 'trigger:path'))
        OR (kind = 'recovered' AND via IN ('delivery', 'local'))
    )
);

CREATE INDEX thread_lesson_triggers_document ON thread_lesson_triggers (project_id, document_id);
CREATE INDEX thread_lesson_triggers_local ON thread_lesson_triggers (actor_id, document_id, last_at)
    WHERE actor_id IS NOT NULL;
