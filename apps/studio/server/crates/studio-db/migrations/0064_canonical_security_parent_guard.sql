-- Rename the function attached to the owned parent guards without replacing its
-- body or either trigger. Existing and newly initialized databases converge.
DO $$
DECLARE
  guard_oid oid;
  guard_schema text;
  guard_name text;
  matching_guards integer;
BEGIN
  SELECT count(DISTINCT t.tgfoid), min(t.tgfoid::text)::oid
    INTO matching_guards, guard_oid
    FROM pg_trigger t
    JOIN pg_class c ON c.oid=t.tgrelid
    JOIN pg_namespace n ON n.oid=c.relnamespace
    WHERE n.nspname=current_schema() AND NOT t.tgisinternal
      AND (c.relname,t.tgname) IN (
        ('resources','resources_security_parent_guard'),
        ('business_units','business_units_security_parent_guard')
      );
  IF matching_guards <> 1 THEN
    RAISE EXCEPTION 'Expected one shared security parent guard function';
  END IF;
  SELECT n.nspname,p.proname INTO guard_schema,guard_name
    FROM pg_proc p JOIN pg_namespace n ON n.oid=p.pronamespace
    WHERE p.oid=guard_oid AND p.pronargs=0 AND n.nspname=current_schema();
  IF guard_name IS NULL THEN
    RAISE EXCEPTION 'Security parent guard must belong to the application schema';
  END IF;
  IF guard_name <> 'studio_security_parent_guard' THEN
    EXECUTE format('ALTER FUNCTION %I.%I() RENAME TO studio_security_parent_guard',guard_schema,guard_name);
  END IF;
END $$;
