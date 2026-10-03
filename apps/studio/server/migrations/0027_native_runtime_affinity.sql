-- Execution ownership is selected by Foundry, never by a model command.
-- Retained rows deliberately stay NULL until an actual origin conversation or
-- an explicitly configured retained runtime establishes their owner.
ALTER TABLE intelligence_invocations ADD COLUMN runtime_owner jsonb;
ALTER TABLE intelligence_routines ADD COLUMN runtime_owner jsonb;

ALTER TABLE intelligence_invocations ADD CONSTRAINT invocation_runtime_owner_shape CHECK ((
    runtime_owner IS NULL OR (
        jsonb_typeof(runtime_owner) = 'object'
        AND runtime_owner ?& ARRAY['runtimeUrl','applicationId','applicationRevision','tenantId','projectId']
        AND runtime_owner - ARRAY['runtimeUrl','applicationId','applicationRevision','tenantId','projectId'] = '{}'::jsonb
        AND jsonb_typeof(runtime_owner->'runtimeUrl') = 'string'
        AND length(runtime_owner->>'runtimeUrl') BETWEEN 1 AND 2048
        AND jsonb_typeof(runtime_owner->'applicationId') = 'string'
        AND length(runtime_owner->>'applicationId') BETWEEN 1 AND 128
        AND jsonb_typeof(runtime_owner->'applicationRevision') = 'string'
        AND length(runtime_owner->>'applicationRevision') BETWEEN 1 AND 512
        AND jsonb_typeof(runtime_owner->'tenantId') = 'string'
        AND length(runtime_owner->>'tenantId') BETWEEN 1 AND 256
        AND jsonb_typeof(runtime_owner->'projectId') = 'string'
        AND length(runtime_owner->>'projectId') BETWEEN 1 AND 256
    )
) IS TRUE);

ALTER TABLE intelligence_routines ADD CONSTRAINT routine_runtime_owner_shape CHECK ((
    runtime_owner IS NULL OR (
        jsonb_typeof(runtime_owner) = 'object'
        AND runtime_owner ?& ARRAY['runtimeUrl','applicationId','applicationRevision','tenantId','projectId']
        AND runtime_owner - ARRAY['runtimeUrl','applicationId','applicationRevision','tenantId','projectId'] = '{}'::jsonb
        AND jsonb_typeof(runtime_owner->'runtimeUrl') = 'string'
        AND length(runtime_owner->>'runtimeUrl') BETWEEN 1 AND 2048
        AND jsonb_typeof(runtime_owner->'applicationId') = 'string'
        AND length(runtime_owner->>'applicationId') BETWEEN 1 AND 128
        AND jsonb_typeof(runtime_owner->'applicationRevision') = 'string'
        AND length(runtime_owner->>'applicationRevision') BETWEEN 1 AND 512
        AND jsonb_typeof(runtime_owner->'tenantId') = 'string'
        AND length(runtime_owner->>'tenantId') BETWEEN 1 AND 256
        AND jsonb_typeof(runtime_owner->'projectId') = 'string'
        AND length(runtime_owner->>'projectId') BETWEEN 1 AND 256
    )
) IS TRUE);
