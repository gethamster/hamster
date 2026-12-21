-- no-transaction
-- The team-model outage lookup reads the calls on one provider connection by start time.
-- Without this index every lookup scanned the table.
-- A failed concurrent build leaves an invalid index, and IF NOT EXISTS then skips it on
-- the retry. Nothing drops it here: after a failed run, drop it by hand before retrying,
-- and check pg_index.indisvalid after the deploy.
CREATE INDEX CONCURRENTLY IF NOT EXISTS model_call_permits_by_connection
    ON model_call_permits ((COALESCE(provider_connection_id, connection_id)), created_at);
