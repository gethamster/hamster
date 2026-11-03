ALTER TABLE provider_model_defaults
 DROP CONSTRAINT provider_model_defaults_check,
 ADD CONSTRAINT provider_model_defaults_check CHECK (
  (scope='personal' AND owner_user_id IS NOT NULL)
  OR (scope='instance' AND owner_user_id IS NULL)
 );
