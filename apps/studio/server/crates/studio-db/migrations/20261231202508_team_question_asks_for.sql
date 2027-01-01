-- Why the delivery agent asked a question, when Hamster can settle it by itself: connecting a
-- coding subscription answers only a question that asked for one. NULL for every other question,
-- for earlier ones and for those an older agent asks. An older Studio neither reads nor writes it.
--
-- Locks: the column is metadata only and rewrites no row. Its check reads the table once under the
-- same lock (34 ms in all on 150,000 made-up rows). It waits for that lock at most the 10 seconds
-- `studio_db::migrate` sets as lock_timeout for every migration; after that the whole migration
-- rolls back and runs again.
ALTER TABLE team_questions
    ADD COLUMN asks_for text CHECK (asks_for IN ('coding_subscription'));
