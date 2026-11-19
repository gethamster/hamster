-- A member with Write Git can reject a thread's Source change from Releases. The
-- rejection is a `source_submissions` row in state `rejected` naming who rejected
-- it and when; `audit_events` keeps the `source.reject` record.
-- The new state check only adds `rejected` to the states every existing row
-- already satisfies, so it is added NOT VALID and needs no later validation scan.
ALTER TABLE source_submissions DROP CONSTRAINT source_submissions_state_check;
ALTER TABLE source_submissions ADD CONSTRAINT source_submissions_state_check
    CHECK (state = ANY (ARRAY['pending', 'approved', 'merged', 'held', 'rejected'])) NOT VALID;
ALTER TABLE source_submissions ADD COLUMN rejected_by uuid;
ALTER TABLE source_submissions ADD COLUMN rejected_at timestamptz;
ALTER TABLE source_submissions ADD CONSTRAINT source_submissions_rejected_by_fkey
    FOREIGN KEY (rejected_by) REFERENCES users(id) NOT VALID;
