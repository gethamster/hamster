-- Preserve the current trigger while adopting the canonical function name.
ALTER FUNCTION studio_security_parent_guard() RENAME TO foundry_security_parent_guard;

-- Byte accounting is independent of verified provider token accounting. NULL on
-- older calls means unknown output: callers must conservatively retain the full
-- invocation allowance rather than infer a refund from a legacy token receipt.
ALTER TABLE intelligence_model_calls
 ADD COLUMN output_bytes_reserved BIGINT CHECK(output_bytes_reserved > 0),
 ADD COLUMN output_bytes_actual BIGINT CHECK(output_bytes_actual >= 0),
 ADD COLUMN bytes_settled_at TIMESTAMPTZ,
 ADD CONSTRAINT native_model_byte_receipt CHECK (
   (output_bytes_actual IS NULL AND bytes_settled_at IS NULL) OR
   (output_bytes_reserved IS NOT NULL AND output_bytes_actual IS NOT NULL AND bytes_settled_at IS NOT NULL)
 );
