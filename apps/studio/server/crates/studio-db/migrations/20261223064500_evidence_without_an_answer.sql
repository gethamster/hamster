-- Background runs that ended without an answer from the model: nobody could send them, they ran
-- out of time, or a restart ended them. They are counted apart from `attempts`, which only a
-- judged proposal raises and whose third deletes the text.
ALTER TABLE vocabulary_evidence ADD COLUMN unanswered bigint DEFAULT 0 NOT NULL;
ALTER TABLE memory_evidence ADD COLUMN unanswered bigint DEFAULT 0 NOT NULL;
