CREATE TABLE managed_tenant_activity (
    tenant_id text PRIMARY KEY,
    last_meaningful_activity_at timestamptz,
    activity_sequence bigint NOT NULL DEFAULT 0 CHECK (activity_sequence >= 0),
    mcp_calls bigint NOT NULL DEFAULT 0 CHECK (mcp_calls >= 0),
    ui_actions bigint NOT NULL DEFAULT 0 CHECK (ui_actions >= 0),
    workspace_events bigint NOT NULL DEFAULT 0 CHECK (workspace_events >= 0),
    next_report_at timestamptz NOT NULL DEFAULT now(),
    pending_report jsonb,
    urgent_report boolean NOT NULL DEFAULT false,
    delivery_lease_until timestamptz,
    last_acknowledged_at timestamptz
);

CREATE TABLE managed_tenant_activity_events (
    tenant_id text NOT NULL REFERENCES managed_tenant_activity(tenant_id) ON DELETE CASCADE,
    event_key text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, event_key)
);
