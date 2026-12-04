-- Add missing B-tree indexes for hot-path Studio conversation, knowledge
-- projection, and workspace thread queries.
--
-- SRE verified on a Foundry production DB copy (backend_operations 4,107 rows /
-- 11 MB, knowledge_file_acceptances 825 rows / 680 kB, workspace_pins 1 row,
-- workspace_discussions & workspace_links empty): each index built in 33-51 ms
-- and the entire migration completed in 49 ms inside one transaction under a
-- 10 s lock_timeout.
--
-- Note: `team_work(conversation_id)` is intentionally omitted because it is
-- already indexed by `team_work_conversation_id_key` (`UNIQUE (conversation_id)`).
-- `pg_trgm` trigram search indexes are deferred because Studio's schema currently
-- installs no PostgreSQL extensions.

-- 1. Conversation provenance, title lookup, admission check, and presentation inputs
--    (`integrations/conversations.rs`, `intelligence/presentation/inputs.rs`,
--    `intelligence/broker/observations.rs`, `intelligence/memory/mod.rs`) filter
--    by `(org_id, resource_id, action)` while the PK leads with `(org_id, actor_id, operation_id)`.
--    Short table scan under migration lock_timeout; building inside the transaction avoids
--    leaving an invalid concurrent index on timeout.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX backend_operations_org_resource_action
    ON backend_operations (org_id, resource_id, action);

-- 2. Thread projection (`workspace/projection.rs`) looks up the latest acceptance
--    by `(file_id, action = 'accept') ORDER BY accepted_at DESC LIMIT 1`, without
--    `project_id` (existing `knowledge_file_acceptances_file` leads with `project_id`).
--    Short table scan under migration lock_timeout.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX knowledge_file_acceptances_file_action_accepted
    ON knowledge_file_acceptances (file_id, action, accepted_at DESC);

-- 3. Thread projection, list loading, status activity checks, and command guards
--    (`workspace/projection.rs`, `workspace/list.rs`, `team_work/status.rs`,
--    `workspace/commands.rs`, `integrations/delivery.rs`) filter by `thread_id`.
--    Short table scan under migration lock_timeout.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX workspace_discussions_thread
    ON workspace_discussions (thread_id);

-- 4. Thread projection (`workspace/projection.rs`) and link deletion
--    (`workspace/commands.rs`) filter `workspace_links` by `thread_id`.
--    Short table scan under migration lock_timeout.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX workspace_links_thread
    ON workspace_links (thread_id);

-- 5. Thread projection (`workspace/projection.rs`) and list loading
--    (`workspace/list.rs`) filter `workspace_pins` by `(user_id, thread_id)`,
--    while the PK is `(user_id, resource_id)`.
--    Short table scan under migration lock_timeout.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX workspace_pins_user_thread
    ON workspace_pins (user_id, thread_id);
