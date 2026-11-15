CREATE TABLE telemetry_alerts (
    id uuid PRIMARY KEY,
    actor_id uuid NOT NULL REFERENCES users(id),
    org_id uuid NOT NULL REFERENCES organizations(id),
    project_id uuid NOT NULL REFERENCES projects(id),
    agent_id uuid REFERENCES agent_connections(id),
    definition jsonb NOT NULL,
    revision bigint NOT NULL DEFAULT 1,
    enabled boolean NOT NULL,
    last_evaluated_at timestamptz,
    last_value double precision,
    breached_since timestamptz,
    firing boolean NOT NULL DEFAULT false,
    incident_id uuid,
    lease_id uuid,
    lease_until timestamptz,
    last_delivery_at timestamptz,
    last_delivery_error text,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);
CREATE TABLE telemetry_alert_deliveries (
    id uuid PRIMARY KEY,
    alert_id uuid NOT NULL REFERENCES telemetry_alerts(id) ON DELETE CASCADE,
    revision bigint NOT NULL,
    payload jsonb NOT NULL,
    state text NOT NULL DEFAULT 'pending' CHECK (state IN ('pending','delivered','cancelled')),
    attempts integer NOT NULL DEFAULT 0,
    next_attempt_at timestamptz NOT NULL DEFAULT now(),
    lease_id uuid,
    lease_until timestamptz,
    created_at timestamptz NOT NULL DEFAULT now()
);
-- New bounded configuration tables are empty when this migration runs.
CREATE INDEX telemetry_alerts_actor_idx ON telemetry_alerts(actor_id, created_at);
CREATE INDEX telemetry_alert_deliveries_pending_idx ON telemetry_alert_deliveries(next_attempt_at) WHERE state='pending';
CREATE TABLE alert_destinations (
    id uuid PRIMARY KEY,
    actor_id uuid NOT NULL REFERENCES users(id),
    name text NOT NULL,
    url text NOT NULL,
    headers jsonb NOT NULL DEFAULT '{}',
    body_template jsonb,
    signing_secret text NOT NULL,
    request_hash text NOT NULL,
    revision bigint NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);
-- New bounded configuration table is empty when this migration runs.
CREATE INDEX alert_destinations_actor_idx ON alert_destinations(actor_id);
