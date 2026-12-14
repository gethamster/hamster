-- Studio keeps the immutable versions in the knowledge store. Record only
-- pointers and the scope of each isolated Chief conversation here.
ALTER TABLE knowledge_maintenance_runs
    ADD COLUMN conversation_id uuid,
    ADD COLUMN review_revision uuid,
    ADD COLUMN review_documents uuid[],
    ADD COLUMN next_cursor uuid,
    ADD COLUMN submitted_at timestamptz;

ALTER TABLE knowledge_maintenance_reviews
    ADD COLUMN run_id uuid,
    ADD COLUMN action text;
