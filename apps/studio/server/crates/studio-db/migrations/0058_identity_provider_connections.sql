-- Reuse session-bound enrollment for an explicitly requested provider connection.
ALTER TABLE identity_enrollment_flows DROP CONSTRAINT identity_enrollment_flows_kind_check;
ALTER TABLE identity_enrollment_flows ADD CONSTRAINT identity_enrollment_flows_kind_check
  CHECK (kind IN ('passkey', 'totp', 'provider')) NOT VALID;
