-- Lesson selection and use, before and after a change (decision "A lesson is served only
-- when its own words match the work" and decision 7fa5b838, "Serve lessons just in time from a
-- compact trigger index"). Read-only: run inside `begin transaction read only; ... rollback;`
-- on Studio's database, with :since and :until as the window (for example 7 days before and
-- 7 days after the release), as `psql -v since="'2026-11-25'" -v until="'2026-12-02'" -f <this file>`.

-- 1. Lessons per thread, by how they reached it (front-loaded binding/guidance vs trigger:error / trigger:path).
WITH all_served AS (
  SELECT thread_id, via, first_at FROM thread_lesson_uses WHERE kind = 'served'
  UNION ALL
  SELECT thread_id, via, first_at FROM thread_lesson_triggers WHERE kind = 'served'
)
SELECT via, count(DISTINCT thread_id) AS threads, count(*) AS served,
       round(count(*)::numeric / nullif(count(DISTINCT thread_id), 0), 1) AS per_thread
FROM all_served
WHERE first_at >= :since AND first_at < :until
GROUP BY via;

-- 2. Why delivered lessons were chosen (expect no key the request merely spells out
--    without the lesson's own words: `request` rows should drop sharply).
SELECT l->'why'->0->>'kind' AS kind, l->'why'->0->>'matched' AS matched, count(*)
FROM team_work w
JOIN LATERAL (SELECT min(first_at) AS at FROM thread_lesson_uses u
              WHERE u.thread_id = w.thread_id AND u.kind = 'served' AND u.via = 'binding') s ON true,
     jsonb_array_elements(w.scope_binding->'lessons') l
WHERE s.at >= :since AND s.at < :until
GROUP BY 1, 2 ORDER BY 3 DESC;

-- 3. Use: threads served a lesson that opened, cited, or recovered with it.
WITH all_events AS (
  SELECT thread_id, document_id, kind, via, first_at FROM thread_lesson_uses
  UNION ALL
  SELECT thread_id, document_id, kind, via, first_at FROM thread_lesson_triggers
),
t AS (
  SELECT thread_id, document_id,
         bool_or(kind = 'served' AND via IN ('binding', 'guidance')) AS front_loaded,
         bool_or(kind = 'served' AND via IN ('trigger:error', 'trigger:path')) AS triggered,
         bool_or(kind = 'opened') AS opened,
         bool_or(kind = 'cited') AS cited,
         bool_or(kind = 'recovered') AS recovered,
         min(first_at) FILTER (WHERE kind = 'served') AS served_at
  FROM all_events GROUP BY 1, 2)
SELECT count(*) FILTER (WHERE served_at IS NOT NULL) AS served,
       count(*) FILTER (WHERE front_loaded) AS front_loaded,
       count(*) FILTER (WHERE triggered) AS triggered,
       count(*) FILTER (WHERE opened) AS opened,
       count(*) FILTER (WHERE cited) AS cited,
       count(*) FILTER (WHERE recovered) AS recovered
FROM t WHERE served_at >= :since AND served_at < :until;

-- 4. Lessons worth a look as `never_used` or `noisy_trigger` (5+ threads, zero opens/citations/recoveries).
WITH all_events AS (
  SELECT thread_id, document_id, kind, via, first_at FROM thread_lesson_uses
  UNION ALL
  SELECT thread_id, document_id, kind, via, first_at FROM thread_lesson_triggers
),
t AS (
  SELECT document_id, thread_id,
         bool_or(kind = 'served' AND via IN ('trigger:error', 'trigger:path')) AS triggered,
         bool_or(kind IN ('opened', 'cited', 'recovered')) AS used
  FROM all_events WHERE first_at >= :since AND first_at < :until GROUP BY 1, 2)
SELECT
  (SELECT count(*) FROM (
    SELECT document_id FROM t GROUP BY 1 HAVING count(*) >= 5 AND NOT bool_or(used)
  ) x) AS never_used,
  (SELECT count(*) FROM (
    SELECT document_id FROM t WHERE triggered GROUP BY 1 HAVING count(*) >= 5 AND NOT bool_or(used)
  ) y) AS noisy_trigger;
