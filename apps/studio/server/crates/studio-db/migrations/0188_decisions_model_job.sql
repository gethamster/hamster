-- The Decisions job of Settings > Models: which key Jev decisions use. It is instance-wide, and
-- a row with no connection means Hamster's platform key. Existing rows hold only the other three
-- jobs and always have a connection, so the new constraints are added NOT VALID.
ALTER TABLE provider_model_defaults DROP CONSTRAINT provider_model_defaults_role_check;
ALTER TABLE provider_model_defaults ADD CONSTRAINT provider_model_defaults_role_check
    CHECK (role IN ('system', 'discovery', 'delivery', 'decisions')) NOT VALID;
-- Only Decisions rows may be NULL (the check below). This Studio's readers of the older jobs join
-- the connection; an older Studio reading the defaults row without a join would not expect NULL,
-- so roll back only after clearing the Decisions choice.
-- squawk-ignore ban-drop-not-null
ALTER TABLE provider_model_defaults ALTER COLUMN connection_id DROP NOT NULL;
ALTER TABLE provider_model_defaults ADD CONSTRAINT provider_model_defaults_decisions_check
    CHECK (role = 'decisions' OR connection_id IS NOT NULL) NOT VALID;
ALTER TABLE provider_model_defaults ADD CONSTRAINT provider_model_defaults_decisions_instance_check
    CHECK (role <> 'decisions' OR scope = 'instance') NOT VALID;
