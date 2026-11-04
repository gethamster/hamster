-- Native model receipts report provider cache reads and writes beside uncached
-- input. input_actual stays the charged input total (uncached + cache reads +
-- cache writes) so every existing budget sum is unchanged; these columns record
-- how much of it was cached. Existing rows predate the split and default to 0,
-- which satisfies the constraint, so it is added NOT VALID without a scan.
ALTER TABLE intelligence_model_calls
 ADD COLUMN cache_read_actual bigint NOT NULL DEFAULT 0,
 ADD COLUMN cache_write_actual bigint NOT NULL DEFAULT 0;
ALTER TABLE intelligence_model_calls
 ADD CONSTRAINT intelligence_model_calls_cache_actual_check CHECK (
  cache_read_actual >= 0 AND cache_write_actual >= 0
  AND cache_read_actual + cache_write_actual <= coalesce(input_actual, 0)
 ) NOT VALID;
