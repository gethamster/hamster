//! Whether everybody who reads one resource also reads another.
use super::*;

/// The active members of `$1` who may read `$3` (the destination) and not `$2` (the source).
///
/// A member is checked only when the two answers can differ. A resource is read through the
/// grants on it, on what it is under, and on the organization. From the nearest resource both
/// are under (`met`) upwards, those are the same grants for both. So a member who holds no
/// grant below that point, on either side, and who may read the destination may read the
/// source too, unless something there is private and stops the grants above it. Then, and
/// when nothing is shared, the walk stopped at its limit (128 steps, as in
/// `authz_scope_grants`), or the source is of a kind a guest never reads, every member is
/// checked.
///
/// The members to check are listed before the first check, which costs far more than the list.
pub(super) const WITHOUT_SOURCE: &str = "WITH RECURSIVE a AS (
    SELECT r.id AS root,r.id,r.parent_id,r.private,r.kind,0 AS depth,ARRAY[r.id] AS seen
    FROM resources r WHERE r.org_id=$1 AND r.id IN ($2,$3)
    UNION ALL
    SELECT a.root,p.id,p.parent_id,p.private,p.kind,a.depth+1,a.seen||p.id
    FROM a CROSS JOIN LATERAL (SELECT r.id,r.parent_id,r.private,r.kind FROM resources r WHERE r.org_id=$1 AND r.id=a.parent_id OFFSET 0) p
    WHERE NOT p.id=ANY(a.seen) AND a.depth<128
), chain AS MATERIALIZED (
    SELECT root,id,private,kind,depth FROM a
), met AS MATERIALIZED (
    SELECT s.depth AS source_depth,d.depth AS destination_depth
    FROM chain s JOIN chain d ON d.id=s.id
    WHERE s.root=$2 AND d.root=$3 ORDER BY s.depth LIMIT 1
), below AS MATERIALIZED (
    SELECT c.root,c.id,c.private FROM chain c CROSS JOIN met m
    WHERE (c.root=$2 AND c.depth<m.source_depth) OR (c.root=$3 AND c.depth<m.destination_depth)
), everybody AS MATERIALIZED (
    SELECT NOT EXISTS(SELECT 1 FROM met)
        OR EXISTS(SELECT 1 FROM chain WHERE depth=128)
        OR EXISTS(SELECT 1 FROM below WHERE root=$2 AND private)
        OR EXISTS(SELECT 1 FROM chain WHERE root=$2 AND depth=0 AND kind IN ('organization','business_unit','project')) AS needed
), holders AS MATERIALIZED (
    SELECT g.subject_id AS user_id FROM below b
    JOIN authz_grants g ON g.org_id=$1 AND g.resource_id=b.id AND g.subject_type='user'
    UNION
    SELECT gm.user_id FROM below b
    JOIN authz_grants g ON g.org_id=$1 AND g.resource_id=b.id AND g.subject_type='group'
    JOIN authz_group_members gm ON gm.org_id=g.org_id AND gm.group_id=g.subject_id
), asked AS MATERIALIZED (
    SELECT m.user_id FROM memberships m CROSS JOIN everybody e
    WHERE m.org_id=$1 AND m.active AND (e.needed OR m.user_id IN (SELECT user_id FROM holders))
)
SELECT asked.user_id FROM asked
WHERE authz_permission_valid($1,asked.user_id,$3,'read',false,ARRAY[]::uuid[])
  AND NOT authz_permission_valid($1,asked.user_id,$2,'read',false,ARRAY[]::uuid[])";

impl Authorization {
    /// Whether every member who may read `destination` may also read `source`.
    pub async fn audience_is_subset_in_tx(
        &self,
        conn: &mut PgConnection,
        org: Uuid,
        source: Uuid,
        destination: Uuid,
    ) -> AppResult<bool> {
        // One member without the source settles it.
        let without: Option<Uuid> = sqlx::query_scalar(&format!("{WITHOUT_SOURCE} LIMIT 1"))
            .bind(org)
            .bind(source)
            .bind(destination)
            .fetch_optional(&mut *conn)
            .await?;
        Ok(without.is_none())
    }
}
