-- Thread screenshots become walkthrough items: each `thread.screenshot` record has an
-- `index` (its place, 0 to 7), a `kind`, a plain-text `caption` and an optional `side`.
-- A record from before had only a `label`: before takes index 0, after index 1, each keeps
-- its label as its side, and its caption names the commit it showed, since the side is shown
-- in front of it ("Before · The base commit"). Its stored object stays where it is.
UPDATE audit_events
SET data = (data - 'label') || jsonb_build_object(
    'index', CASE data->>'label' WHEN 'before' THEN 0 ELSE 1 END,
    'kind', 'image',
    'caption', CASE data->>'label' WHEN 'before' THEN 'The base commit' ELSE 'The final commit' END,
    'side', data->>'label'
)
WHERE action = 'thread.screenshot' AND data ? 'label';
