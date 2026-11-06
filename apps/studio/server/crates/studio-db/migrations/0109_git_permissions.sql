-- Git actions use the same role, grant, inheritance, and denial rules as other
-- project permissions. Existing role definitions and grants are unchanged.
ALTER TABLE authz_roles DROP CONSTRAINT authz_roles_actions_check;
ALTER TABLE authz_roles ADD CONSTRAINT authz_roles_actions_check CHECK (
    cardinality(actions) > 0 AND actions <@ ARRAY[
        'read', 'create', 'comment', 'edit', 'review', 'approve', 'execute',
        'release', 'git_read', 'git_write', 'git_merge', 'manage_access',
        'manage_org', 'delegate'
    ]::text[]
) NOT VALID;
