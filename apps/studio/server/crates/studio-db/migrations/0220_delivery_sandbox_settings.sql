-- Settings > Delivery (decision "Delivery sandboxes have a size and a Docker setting"):
-- each project's Docker mode, the size a new delivery sandbox starts at and the largest
-- size it may step up to, never below the default. Every existing row takes the defaults,
-- which the check admits, so the constraint is added NOT VALID and needs no validating scan.
ALTER TABLE projects
 ADD COLUMN delivery_docker text NOT NULL DEFAULT 'automatic',
 ADD COLUMN delivery_size text NOT NULL DEFAULT 'standard',
 ADD COLUMN delivery_largest_size text NOT NULL DEFAULT 'large';
ALTER TABLE projects ADD CONSTRAINT projects_delivery_sandbox_check
 CHECK (delivery_docker IN ('automatic', 'always', 'off')
        AND delivery_size IN ('small', 'standard', 'large', 'extra-large')
        AND delivery_largest_size IN ('small', 'standard', 'large', 'extra-large')
        AND array_position(ARRAY['small', 'standard', 'large', 'extra-large'], delivery_size)
            <= array_position(ARRAY['small', 'standard', 'large', 'extra-large'], delivery_largest_size)) NOT VALID;

-- The size and Docker state each sandbox allocation (one delivery binding) started with,
-- as the lifecycle owner reported them. NULL where an older owner reported neither.
ALTER TABLE team_delivery_bindings
 ADD COLUMN sandbox_size text,
 ADD COLUMN sandbox_docker boolean;

-- The thread sandbox sizes the installation's lifecycle owner last said it may place.
-- One row; Studio offers only these sizes on Settings > Delivery.
CREATE TABLE delivery_sandbox_offer (
  id boolean PRIMARY KEY DEFAULT true CHECK (id),
  sizes text[] NOT NULL,
  reported_at timestamptz NOT NULL DEFAULT now()
);
