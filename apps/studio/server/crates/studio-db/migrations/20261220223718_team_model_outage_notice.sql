-- One admin DM per team-model outage: when it was sent, which admins it reached, and the
-- connection whose call failed (only a later success on it ends the outage).

ALTER TABLE organizations
    ADD COLUMN model_outage_notified_at timestamp with time zone,
    ADD COLUMN model_outage_told text[],
    ADD COLUMN model_outage_connection uuid;
