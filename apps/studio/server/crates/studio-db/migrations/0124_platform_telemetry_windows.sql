CREATE TABLE platform_telemetry_windows (
    window_start timestamptz PRIMARY KEY,
    summary jsonb NOT NULL
);
