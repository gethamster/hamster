-- Project defaults use an empty environment; named environments override by name.
-- Secret values belong to the credential store. Only their opaque references
-- are retained here, alongside authorization and revision metadata.
CREATE TABLE project_variables (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    project_id UUID NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    environment TEXT NOT NULL DEFAULT '' CHECK (length(environment) <= 128),
    name TEXT NOT NULL CHECK (name ~ '^[A-Z_][A-Z0-9_]{0,127}$'),
    kind TEXT NOT NULL CHECK (kind IN ('variable', 'secret')),
    value TEXT,
    secret_reference TEXT,
    consumers TEXT[] NOT NULL DEFAULT '{}',
    revision BIGINT NOT NULL DEFAULT 1 CHECK (revision > 0),
    updated_by UUID REFERENCES users(id) ON DELETE SET NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (project_id, environment, name),
    CHECK (consumers <@ ARRAY['delivery', 'build', 'publication', 'deployment']::TEXT[]),
    CHECK (
        (kind = 'variable' AND value IS NOT NULL AND octet_length(value) <= 65536 AND secret_reference IS NULL)
        OR
        (kind = 'secret' AND value IS NULL AND secret_reference IS NOT NULL AND length(secret_reference) BETWEEN 1 AND 256)
    )
);
