-- The thread page reads a resource's own audit events by action on every poll: who put each
-- document on the thread, its reviews, the local sessions and where the thread started. With
-- only the organization index each of those reads scans the organization's whole history.
-- Built in the migration's transaction: audit writes wait while it builds, once, at start. A
-- concurrent build waits for every open transaction and can miss the migration lock timeout.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX audit_events_resource ON audit_events (resource_id, action, id);
