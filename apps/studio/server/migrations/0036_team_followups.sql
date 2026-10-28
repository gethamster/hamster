-- Continuation attribution and retry identity are independent of the private session owner.
ALTER TABLE team_deliveries ADD COLUMN origin_actor_id uuid REFERENCES users(id);
ALTER TABLE team_deliveries ADD COLUMN origin_grant_id uuid REFERENCES agent_connections(id);
ALTER TABLE team_deliveries ADD COLUMN operation_id text;
CREATE UNIQUE INDEX team_delivery_operation ON team_deliveries(thread_id,origin_actor_id,operation_id);
