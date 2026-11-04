-- Native model receipts report how much of their input the provider read from
-- or wrote to its prompt cache. input_actual stays the charged input total, so
-- every existing budget sum is unchanged; these columns record the cached share.
-- Settlement rejects a share larger than the total. Existing rows predate the
-- split and default to 0, which satisfies the check, so it is added NOT VALID.
ALTER TABLE intelligence_model_calls
 ADD COLUMN cache_read_actual bigint NOT NULL DEFAULT 0,
 ADD COLUMN cache_write_actual bigint NOT NULL DEFAULT 0;
ALTER TABLE intelligence_model_calls
 ADD CONSTRAINT intelligence_model_calls_cache_actual_check
 CHECK (cache_read_actual >= 0 AND cache_write_actual >= 0) NOT VALID;
