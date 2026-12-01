-- Lessons served and opened before lesson measurement started (20261201011219_thread_lesson_uses).
-- Without this, every lesson read "no thread has used this lesson yet" although earlier
-- deliveries were bound to lessons and their sandboxes read them.
--
--   served  binding   every delivery whose binding names lessons, at the time its thread opened
--   opened  delivery  what its sandbox's fetch log still holds (90 days): a lesson file it opened
--                     in its knowledge copy, read on demand, or named in a command it ran
--
-- Local guidance reads and citations from before measurement left no record to count.
-- Rows that already exist are kept as they are.
INSERT INTO thread_lesson_uses (thread_id, project_id, document_id, kind, via, path, title, first_at, last_at)
SELECT DISTINCT ON (w.thread_id, (l->>'fileId')::uuid)
    w.thread_id, w.project_id, (l->>'fileId')::uuid, 'served', 'binding',
    left(btrim(coalesce(l->>'path', '')), 512), left(btrim(coalesce(l->>'title', '')), 500),
    r.created_at, r.created_at
FROM team_work w
JOIN resources r ON r.id = w.thread_id
CROSS JOIN LATERAL jsonb_array_elements(
    CASE WHEN jsonb_typeof(w.scope_binding->'lessons') = 'array' THEN w.scope_binding->'lessons' ELSE '[]'::jsonb END
) AS l
WHERE l->>'fileId' ~* '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
ON CONFLICT (thread_id, document_id, kind, via) DO NOTHING;

INSERT INTO thread_lesson_uses (thread_id, project_id, document_id, kind, via, path, title, times, first_at, last_at)
SELECT s.thread_id, s.project_id, s.document_id, 'opened', 'delivery', s.path, s.title,
    count(*), min(f.at), max(f.at)
FROM thread_lesson_uses s
JOIN thread_knowledge_fetches f ON f.thread_id = s.thread_id
WHERE s.kind = 'served' AND s.via = 'binding'
  AND (
      (f.kind = 'opened' AND s.path <> '' AND f.target = s.path)
      OR (f.kind = 'read' AND f.document_id = s.document_id)
      OR (f.kind = 'searched' AND s.path <> ''
          AND (strpos(f.target, '/' || s.path) > 0 OR strpos(f.target, ' ' || s.path) > 0))
  )
GROUP BY s.thread_id, s.project_id, s.document_id, s.path, s.title
ON CONFLICT (thread_id, document_id, kind, via) DO NOTHING;
