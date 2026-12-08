-- no-transaction
-- not rollback-safe: later asks may reuse a cancel key, so the old uniqueness cannot be restored.
-- A cancel key belongs to one ask, so follow-up asks can reuse it. The existing
-- (conversation_id, ask_operation) primary key already makes each cancel idempotent.
DROP INDEX CONCURRENTLY IF EXISTS conversation_ask_cancellations_operation;
