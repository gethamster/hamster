-- Background runs that ended without an answer from the model: nobody could send them, they ran
-- out of time, or a restart ended them. They are counted apart from `attempts`, which only a
-- judged proposal raises and whose third deletes the text.
--
-- Both ALTERs change the catalog only and rewrite no row. They wait for their table lock at most
-- the 10 seconds `studio_db::migrate` sets as lock_timeout for every migration; after that the
-- whole migration rolls back and runs again.
ALTER TABLE vocabulary_evidence ADD COLUMN unanswered bigint DEFAULT 0 NOT NULL;
ALTER TABLE memory_evidence ADD COLUMN unanswered bigint DEFAULT 0 NOT NULL;

-- Text that waits now carries earlier runs without an answer as attempts. Studio moves them over
-- once: the first Studio to start takes a row from here and corrects that table in the same
-- transaction, for runs that ended before `requested_at`. After that this table is empty.
CREATE TABLE evidence_recounts (
    kind text PRIMARY KEY,
    requested_at timestamptz DEFAULT now() NOT NULL
);
INSERT INTO evidence_recounts (kind) VALUES ('vocabulary'), ('memory');
