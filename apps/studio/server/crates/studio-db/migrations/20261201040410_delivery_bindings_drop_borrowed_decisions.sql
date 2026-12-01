-- A delivery's binding no longer keeps decisions or methods that came only from a topic
-- borrowed from a note the request's words happened to match (decision "Decisions bind only by
-- the work's own topics"). Selection seeded such notes by relevance and let their broad
-- applies_to keys bind every decision sharing one; it now takes keys only from the seeds the
-- work names itself.
--
-- A binding records why each decision applies. An entry is dropped when every reason is an
-- applies_to key matched against a seed ("matched": "seed") and that key is neither one of the
-- bound scope's keys nor one of the bound vocabulary terms' keys: a delivery's only named seeds
-- are its scope and the terms its request names. Entries bound by a link, by the request's own
-- words or by an alias stay. requiredCount drops by the entries removed.
WITH own AS (
    SELECT w.thread_id, array(
        SELECT lower(btrim(k)) FROM jsonb_array_elements_text(
            CASE WHEN jsonb_typeof(w.scope_binding->'scope'->'appliesTo') = 'array'
                 THEN w.scope_binding->'scope'->'appliesTo' ELSE '[]'::jsonb END) AS k
        UNION
        SELECT lower(btrim(k)) FROM jsonb_array_elements(
            CASE WHEN jsonb_typeof(w.scope_binding->'vocabulary') = 'array'
                 THEN w.scope_binding->'vocabulary' ELSE '[]'::jsonb END) AS v,
            jsonb_array_elements_text(
                CASE WHEN jsonb_typeof(v->'appliesTo') = 'array' THEN v->'appliesTo' ELSE '[]'::jsonb END) AS k
    ) AS keys
    FROM team_work w
    WHERE jsonb_typeof(w.scope_binding) = 'object'
),
kept AS (
    SELECT w.thread_id, part,
        coalesce(jsonb_agg(e ORDER BY n) FILTER (WHERE NOT (
            jsonb_typeof(e->'why') = 'array' AND jsonb_array_length(e->'why') > 0
            AND NOT EXISTS (
                SELECT 1 FROM jsonb_array_elements(e->'why') AS y
                WHERE NOT (y->>'kind' = 'appliesTo' AND y->>'matched' = 'seed'
                           AND NOT (lower(btrim(y->>'key')) = ANY (o.keys)))
            )
        )), '[]'::jsonb) AS entries,
        count(*) AS before
    FROM team_work w
    JOIN own o USING (thread_id)
    CROSS JOIN unnest(ARRAY['decisions', 'method']) AS part
    CROSS JOIN LATERAL jsonb_array_elements(
        CASE WHEN jsonb_typeof(w.scope_binding->part) = 'array' THEN w.scope_binding->part ELSE '[]'::jsonb END
    ) WITH ORDINALITY AS x(e, n)
    GROUP BY w.thread_id, part
),
changed AS (
    SELECT thread_id,
        jsonb_object_agg(part, entries) AS parts,
        sum(before - jsonb_array_length(entries)) AS removed
    FROM kept
    GROUP BY thread_id
    HAVING bool_or(jsonb_array_length(entries) < before)
)
UPDATE team_work w
SET scope_binding = w.scope_binding || c.parts
    || CASE WHEN jsonb_typeof(w.scope_binding->'selection'->'requiredCount') = 'number'
            THEN jsonb_build_object('selection', (w.scope_binding->'selection') || jsonb_build_object(
                 'requiredCount', greatest((w.scope_binding->'selection'->>'requiredCount')::numeric - c.removed, 0)))
            ELSE '{}'::jsonb END
FROM changed c
WHERE w.thread_id = c.thread_id;
