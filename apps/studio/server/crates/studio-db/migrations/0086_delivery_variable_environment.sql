-- Existing projects continue resolving project-default delivery variables.
ALTER TABLE projects
 ADD COLUMN delivery_variable_environment text NOT NULL DEFAULT '',
 ADD COLUMN delivery_variable_revision bigint NOT NULL DEFAULT 1;
ALTER TABLE projects ADD CONSTRAINT projects_delivery_variable_environment_check
 CHECK (length(delivery_variable_environment) <= 128
        AND delivery_variable_environment !~ '[^a-zA-Z0-9_.-]'
        AND delivery_variable_revision > 0) NOT VALID;
