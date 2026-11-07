-- The recovery a System continuation reports: set when the continuation (or a
-- retry's copy of it) is inserted, NULL for every other delivery. Earlier
-- continuations are linked by a separate backfill, not here.
ALTER TABLE team_deliveries ADD COLUMN recovery_generation bigint;
ALTER TABLE team_deliveries ADD CONSTRAINT team_deliveries_recovery_fkey
    FOREIGN KEY (thread_id, recovery_generation)
    REFERENCES team_delivery_recoveries (thread_id, generation) NOT VALID;
