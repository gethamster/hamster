-- A member who decided a proposal on a thread, or commented on the thread or on one of its
-- proposals or changes, is one of the thread's people and follows it. Studio now writes both
-- when they act (`thread_conversation::take_part`); this lists the people who acted before.
-- A member removed from a thread stays removed. Both tables are small.

INSERT INTO workspace_thread_members (thread_id, user_id, role)
SELECT DISTINCT a.thread_id, a.actor_id, 'member'
FROM thread_activity a
JOIN workspace_threads t ON t.id = a.thread_id
JOIN users u ON u.id = a.actor_id
WHERE a.kind IN ('decision', 'comment')
  AND NOT EXISTS (
      SELECT 1 FROM thread_subscriptions s
      WHERE s.thread_id = a.thread_id AND s.member_id = a.actor_id
        AND NOT s.subscribed AND s.reason = 'removed'
  )
ON CONFLICT (thread_id, user_id) DO NOTHING;

-- Commenting already followed the thread; deciding did not. An earlier unsubscribe is kept.
INSERT INTO thread_subscriptions (thread_id, member_id, org_id, reason)
SELECT DISTINCT a.thread_id, a.actor_id, a.org_id, 'decided'
FROM thread_activity a
JOIN resources r ON r.id = a.thread_id AND r.kind = 'thread' AND r.org_id = a.org_id
JOIN users u ON u.id = a.actor_id
WHERE a.kind = 'decision'
ON CONFLICT (thread_id, member_id) DO NOTHING;
