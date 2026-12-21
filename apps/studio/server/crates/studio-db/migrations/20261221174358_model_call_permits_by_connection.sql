-- no-transaction
-- The team-model outage lookup reads the calls on one provider connection by start time.
-- Without this index every lookup scanned the table.
-- Drop an invalid index left by a failed concurrent build before retrying.
CREATE INDEX CONCURRENTLY IF NOT EXISTS model_call_permits_by_connection
    ON model_call_permits ((COALESCE(provider_connection_id, connection_id)), created_at);
