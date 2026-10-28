-- Observations link System work to Adam's owning session/provider. No draft bytes.
ALTER TABLE team_work ADD COLUMN workspace_id uuid NOT NULL DEFAULT gen_random_uuid();
ALTER TABLE team_work ADD COLUMN workspace_observation jsonb;
