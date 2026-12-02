-- Lesson selection and use, before and after a change (decision "A lesson is served only
-- when its own words match the work", thread "Lessons reach sessions, and the right ones are
-- chosen"). Read-only: run inside `begin transaction read only; ... rollback;` on Studio's
-- database, with :since and :until as the window (for example 7 days before and 7 days after
-- the release), as `psql -v since="'2026-11-25'" -v until="'2026-12-02'" -f <this file>`.

-- 1. Lessons per thread, by how they reached it (expect fewer than the cap, often none).
SELECT via, count(DISTINCT thread_id) AS threads, count(*) AS served,
       round(count(*)::numeric / nullif(count(DISTINCT thread_id), 0), 1) AS per_thread
FROM thread_lesson_uses
WHERE kind = 'served' AND first_at >= :since AND first_at < :until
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

-- 3. Use: threads served a lesson that opened or cited it (expect citations above 0).
WITH t AS (
  SELECT thread_id, document_id,
         bool_or(kind = 'opened') AS opened, bool_or(kind = 'cited') AS cited,
         min(first_at) FILTER (WHERE kind = 'served') AS served_at
  FROM thread_lesson_uses GROUP BY 1, 2)
SELECT count(*) FILTER (WHERE served_at IS NOT NULL) AS served,
       count(*) FILTER (WHERE opened) AS opened,
       count(*) FILTER (WHERE cited) AS cited
FROM t WHERE served_at >= :since AND served_at < :until;

-- 4. Lessons worth a look as `never_used` (served to 5+ threads, none opened or cited).
WITH t AS (
  SELECT document_id, thread_id, bool_or(kind IN ('opened', 'cited')) AS used
  FROM thread_lesson_uses WHERE first_at >= :since AND first_at < :until GROUP BY 1, 2)
SELECT count(*) AS never_used FROM (
  SELECT document_id FROM t GROUP BY 1 HAVING count(*) >= 5 AND NOT bool_or(used)) x;
