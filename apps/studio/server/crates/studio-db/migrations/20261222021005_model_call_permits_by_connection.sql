-- no-transaction
-- The team-model outage lookup reads one model's calls on one provider connection by start time.
-- This index serves those reads. Finding the conversation's own latest failed call still
-- scans the table once per lookup.
-- A failed concurrent build leaves an invalid index, and IF NOT EXISTS then skips it on
-- the retry. Nothing drops it here: after a failed run, drop it by hand before retrying,
-- and check pg_index.indisvalid after the deploy.
CREATE INDEX CONCURRENTLY IF NOT EXISTS model_call_permits_by_connection
    ON model_call_permits ((COALESCE(provider_connection_id, connection_id)), model_id, created_at);
