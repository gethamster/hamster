-- One "Picked up by" line per agent (decision "An agent that acts on a thread comment or teammate
-- message marks it Picked up by that agent"): a member's agent marks an entry once, whatever key
-- it sends. A second mark by the same member and agent returns the first.
--
-- Earlier duplicates, if any, keep their first mark; the later ones were never shown apart.
DELETE FROM thread_activity d
USING thread_activity k
WHERE d.kind = 'picked_up' AND k.kind = 'picked_up'
  AND d.org_id = k.org_id AND d.actor_id = k.actor_id AND d.subject_id = k.subject_id
  AND d.data->>'agent' IS NOT DISTINCT FROM k.data->>'agent'
  AND (d.created_at, d.id) > (k.created_at, k.id);

-- thread_activity holds few picked_up rows; the build holds its writes once, briefly.
-- squawk-ignore require-concurrent-index-creation
CREATE UNIQUE INDEX thread_activity_one_pickup
    ON thread_activity (org_id, actor_id, subject_id, (data->>'agent'))
    WHERE kind = 'picked_up';
