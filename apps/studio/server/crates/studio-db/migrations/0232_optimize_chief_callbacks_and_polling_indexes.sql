-- Optimize hot Studio callbacks (`budget.reserve`, `collaboration.decisions`,
-- `sources::revalidate`) and 1-second background polling loops that previously
-- performed full-table scans on every tick.

-- 1. chief_dispatch (`admission::dispatch_one`) polls pending browser admissions every 1 s.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX backend_operations_browser_admission_pending
    ON backend_operations (updated_at, operation_id)
    WHERE action = 'agent_message'
      AND request->>'browserAdmission' = 'true'
      AND state IN ('pending', 'dispatching', 'unknown');

-- 2. team_dispatch (`NEXT_DELIVERY`) polls due queued deliveries every 1 s.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX team_deliveries_queued_due
    ON team_deliveries (next_attempt_at, sequence)
    WHERE state = 'queued';

-- 3. team_work::reconcile_one polls running threads every 1 s.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX team_work_running_updated
    ON team_work (updated_at)
    WHERE state = 'running';

-- 4. collaboration.decisions (`linked_deliveries`) looks up threads by org, project, and scope id.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX team_work_org_project_scope
    ON team_work (org_id, project_id, (scope_binding->'scope'->>'id'))
    WHERE scope_binding->'scope'->>'id' IS NOT NULL;

-- 5. minion::reconcile_one polls suspend_requested environments every 1 s.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX team_delivery_environments_suspend_requested
    ON team_delivery_environments (updated_at)
    WHERE phase = 'suspend_requested';

-- 6. collaboration.decisions looks up threads with unanswered team_questions.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX team_questions_unanswered_thread
    ON team_questions (thread_id)
    WHERE answer IS NULL;

-- 7. summary::backfill_one polls untitled conversations when transcript_sync is idle.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX agent_conversations_title_backfill
    ON agent_conversations (created_at DESC)
    WHERE title IS NULL
       OR (title = 'Conversation with Chief' AND title_source = 'message');

-- 8. sources::revalidate checks whether any active intelligence_records row supersedes a resource.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX intelligence_records_supersedes_active
    ON intelligence_records (supersedes_id)
    WHERE supersedes_id IS NOT NULL
      AND tombstoned_at IS NULL;
