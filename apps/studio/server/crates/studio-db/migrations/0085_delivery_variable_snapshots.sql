-- Existing delivery generations keep their original environment until replacement.
ALTER TABLE team_delivery_bindings ADD COLUMN variables_snapshot jsonb;
COMMENT ON COLUMN team_delivery_bindings.variables_snapshot IS
    'Project variable values and revisions fixed for one delivery generation; never secret values. NULL predates project variable injection.';
