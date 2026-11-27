-- The knowledge a delivery sandbox used, one row per use (accepted decisions "Delivery sandboxes
-- start with the thread's guidance and an index, and fetch other knowledge on demand" and "A
-- delivery sandbox fetches knowledge with a knowledge command"). No cap on uses per delivery: the
-- log shows how many documents deliveries really use. Rows are kept 90 days, then deleted
-- (`team_work::knowledge_fetches::RETENTION_DAYS`), as telemetry and media are swept.
--
-- kind:
--   opened    a file the coding session opened in the sandbox's knowledge copy
--   searched  a search or listing it ran over that copy (target is the command or pattern)
--   read      a document fetched on demand (target is its path)
--   search    an on-demand search (target is the search as the session gave it)
--   words     a ranked on-demand word search (target is the words)
--   failed    an on-demand fetch that did not succeed (target says which and why), so an
--             outage miss is told apart from a document that was not needed
-- results is the number of documents a fetch returned, when it is one.
CREATE TABLE thread_knowledge_fetches (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    thread_id uuid NOT NULL REFERENCES team_work(thread_id) ON DELETE CASCADE,
    generation bigint NOT NULL CHECK (generation > 0),
    kind text NOT NULL CHECK (kind IN ('opened', 'searched', 'read', 'search', 'words', 'failed')),
    target text NOT NULL CHECK (char_length(target) BETWEEN 1 AND 1000),
    document_id uuid,
    revision uuid,
    results bigint CHECK (results >= 0),
    at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX thread_knowledge_fetches_thread_at ON thread_knowledge_fetches (thread_id, at);
CREATE INDEX thread_knowledge_fetches_at ON thread_knowledge_fetches (at);
