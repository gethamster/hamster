-- Studio records when it observes a pushed head, independently of review and merge work.
-- Existing changes conservatively use created_at until a new head is observed.
-- Nullable lets an earlier Studio keep writing without refreshing stale work.
ALTER TABLE source_submissions ADD COLUMN head_pushed_at timestamptz;
