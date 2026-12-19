-- When each backend operation was first recorded. updated_at moves on every state change, so it
-- cannot tell which of a member's messages came last (the delivery gate reads the newest one).
-- A constant default needs no table rewrite: existing rows share the migration time and keep
-- their updated_at order behind it.
ALTER TABLE backend_operations ADD COLUMN IF NOT EXISTS created_at timestamp with time zone DEFAULT now() NOT NULL;
