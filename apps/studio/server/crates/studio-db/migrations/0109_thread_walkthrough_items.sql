-- Thread screenshots become walkthrough items: each `thread.screenshot` record has an
-- `index` (its place, 0 to 7), a `kind`, a plain-text `caption` and an optional `side`.
-- A record from before had only a `label`: before takes index 0, after index 1, each keeps
-- its label as its side and is captioned with it. Its stored object stays where it is.
UPDATE audit_events
SET data = (data - 'label') || jsonb_build_object(
    'index', CASE data->>'label' WHEN 'before' THEN 0 ELSE 1 END,
    'kind', 'image',
    'caption', CASE data->>'label' WHEN 'before' THEN 'Before' ELSE 'After' END,
    'side', data->>'label'
)
WHERE action = 'thread.screenshot' AND data ? 'label';
