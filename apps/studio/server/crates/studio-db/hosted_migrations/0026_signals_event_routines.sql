-- Event routines reuse the existing grant, occurrence, invocation and inbox owners.
ALTER TABLE intelligence_routines
    ADD COLUMN trigger jsonb NOT NULL DEFAULT '{"kind":"calendar"}'::jsonb,
    ADD COLUMN source_cursor varchar(128),
    ADD COLUMN source_polled_at timestamptz,
    ALTER COLUMN timezone DROP NOT NULL,
    ALTER COLUMN local_time DROP NOT NULL,
    ALTER COLUMN weekdays DROP NOT NULL,
    ALTER COLUMN next_due_at DROP NOT NULL;

ALTER TABLE intelligence_routines ADD CONSTRAINT routine_trigger_shape CHECK ((
    jsonb_typeof(trigger) = 'object' AND trigger ? 'kind' AND (
        (trigger->>'kind' = 'calendar'
            AND timezone IS NOT NULL AND local_time IS NOT NULL
            AND weekdays IS NOT NULL AND next_due_at IS NOT NULL
            AND source_cursor IS NULL AND source_polled_at IS NULL)
        OR
        (trigger->>'kind' = 'signals.finding.created.v1'
            AND action = 'agent.invoke'
            AND timezone IS NULL AND local_time IS NULL
            AND weekdays IS NULL AND next_due_at IS NULL)
    )
) IS TRUE);

ALTER TABLE intelligence_routine_occurrences
    ADD COLUMN source_event_id uuid REFERENCES intelligence_events(id),
    ADD COLUMN source_event_hash varchar(64),
    ADD COLUMN source_ref jsonb;

ALTER TABLE intelligence_routine_occurrences ADD CONSTRAINT routine_source_event_shape CHECK (
    (source_event_id IS NULL AND source_event_hash IS NULL AND source_ref IS NULL)
    OR (source_event_id IS NOT NULL AND source_event_hash IS NOT NULL
        AND source_event_hash ~ '^[0-9a-f]{64}$'
        AND source_ref IS NOT NULL AND jsonb_typeof(source_ref) = 'object')
);

CREATE UNIQUE INDEX routine_source_event_identity
    ON intelligence_routine_occurrences(routine_id, source_event_id)
    WHERE source_event_id IS NOT NULL;
