-- The Built-in coding job of Settings > Models: the model a delivery writes code with when no
-- coding subscription is connected. It is one choice for the whole instance. No existing row
-- holds the new job, so the constraints are added NOT VALID, as for the Decisions job.
-- An older Studio ignores such a row.
ALTER TABLE provider_model_defaults DROP CONSTRAINT provider_model_defaults_role_check;
ALTER TABLE provider_model_defaults ADD CONSTRAINT provider_model_defaults_role_check
    CHECK (role IN ('system', 'discovery', 'delivery', 'decisions', 'coding')) NOT VALID;
ALTER TABLE provider_model_defaults ADD CONSTRAINT provider_model_defaults_coding_instance_check
    CHECK (role <> 'coding' OR scope = 'instance') NOT VALID;
