-- One outstanding challenge and one current session per approved machine.
CREATE TABLE build_runner_challenges (
    runner_id UUID PRIMARY KEY REFERENCES build_runners(id) ON DELETE CASCADE,
    nonce TEXT NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL
);

CREATE TABLE build_runner_sessions (
    runner_id UUID PRIMARY KEY REFERENCES build_runners(id) ON DELETE CASCADE,
    session_id UUID NOT NULL UNIQUE,
    token_hash BYTEA UNIQUE,
    reported BOOLEAN NOT NULL DEFAULT FALSE,
    expires_at TIMESTAMPTZ NOT NULL,
    last_seen TIMESTAMPTZ,
    capabilities JSONB NOT NULL DEFAULT '[]',
    -- Slots measure a single Mac's concurrent builds. Dispatch reads an int.
    -- squawk-ignore prefer-bigint-over-int
    slots INTEGER NOT NULL DEFAULT 0 CHECK (slots >= 0),
    -- squawk-ignore prefer-bigint-over-int
    free_slots INTEGER NOT NULL DEFAULT 0 CHECK (free_slots BETWEEN 0 AND slots),
    free_cpu DOUBLE PRECISION NOT NULL DEFAULT 0 CHECK (free_cpu >= 0),
    free_memory_bytes BIGINT NOT NULL DEFAULT 0 CHECK (free_memory_bytes >= 0),
    free_disk_bytes BIGINT NOT NULL DEFAULT 0 CHECK (free_disk_bytes >= 0)
);
