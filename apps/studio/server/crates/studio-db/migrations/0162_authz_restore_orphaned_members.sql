-- Repair after 0161. That migration removed every grant of the eight earlier built-in roles
-- that Studio had not made itself, including the roles admins gave by hand. A member whose
-- access came only from such a grant kept the membership but lost every role, and saw no
-- projects. The removed grants cannot be read back, so each active member (not a guest) who
-- holds no role on the organization, directly or through a group, becomes a Contributor
-- there. An admin then sets each person's role in People.
--
-- The repair only adds grants: it never changes or removes one, and a member who already has
-- a tier on the organization is left as they are. The grant has no lineage and the source of
-- an invitation, as an accepted invitation would give.
WITH orphaned AS (
  SELECT m.org_id, m.user_id, tier.id AS role_id
  FROM memberships m
  JOIN users u ON u.id=m.user_id AND u.active
  JOIN authz_roles tier ON tier.org_id=m.org_id AND tier.tier=2
  WHERE m.active AND m.kind='member'
    AND NOT EXISTS(
      SELECT 1 FROM authz_grants g JOIN authz_roles r ON r.org_id=g.org_id AND r.id=g.role_id AND r.tier IS NOT NULL
      WHERE g.org_id=m.org_id AND g.resource_id=m.org_id AND g.effect='allow'
        AND (g.expires_at IS NULL OR g.expires_at>now())
        AND (
          (g.subject_type='user' AND g.subject_id=m.user_id)
          OR (g.subject_type='group' AND EXISTS(
            SELECT 1 FROM authz_group_members gm WHERE gm.group_id=g.subject_id AND gm.user_id=m.user_id))
        ))
), restored AS (
  INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,delegable,expires_at,source)
  SELECT gen_random_uuid(),o.org_id,o.org_id,'user',o.user_id,o.role_id,'allow',false,NULL,'invitation'
  FROM orphaned o
  ON CONFLICT DO NOTHING
  RETURNING org_id
), changed AS (
  -- Studio pods drop cached decisions for the organizations whose grants change.
  UPDATE organizations o SET auth_revision=auth_revision+1
  WHERE o.id IN (SELECT DISTINCT org_id FROM restored)
  RETURNING o.id,o.auth_revision
)
INSERT INTO authz_invalidation_outbox(org_id,revision) SELECT id,auth_revision FROM changed;
