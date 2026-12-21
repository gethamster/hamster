-- One admin DM per team-model outage: when it was sent and which admins it reached.

ALTER TABLE organizations
    ADD COLUMN model_outage_notified_at timestamp with time zone,
    ADD COLUMN model_outage_told text[];
