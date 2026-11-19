//! Guards on a tier assignment. A new tier on a resource masks the subject's tier grants on
//! the resource's ancestors and, at the organization, replaces the subject's tenant identity,
//! invitation and bootstrap grants there (migration 0155). Giving a tier can therefore lower
//! someone, so it asks for the authority that removing those grants asks for.
use super::{ACTIONS, Authorization, TIER_SOURCE, tiers::delegated_actions};
use crate::error::{AppError, AppResult};
use sqlx::PgConnection;
use uuid::Uuid;

/// What a tier change must not break, read before the change and checked after it.
pub(super) struct TierChange {
    org: Uuid,
    resource: Uuid,
    /// The member's actions on the resource before the change; `None` for a group.
    user: Option<(Uuid, Vec<bool>)>,
    /// The actions the actor can delegate on the resource.
    delegable: Vec<bool>,
    had_admin: bool,
}

/// Grants of one subject that a tier on `$2` would replace, mask or strip.
const AFFECTED: &str = "WITH RECURSIVE a AS (
    SELECT id,parent_id,ARRAY[id] AS seen FROM resources WHERE org_id=$1 AND id=$2
    UNION ALL SELECT p.id,p.parent_id,a.seen||p.id FROM resources p JOIN a ON p.id=a.parent_id
    WHERE p.org_id=$1 AND NOT p.id=ANY(a.seen) AND cardinality(a.seen)<128
  )
  SELECT g.resource_id,r.actions,r.tier FROM authz_grants g
  JOIN authz_roles r ON r.org_id=g.org_id AND r.id=g.role_id
  WHERE g.org_id=$1 AND g.subject_type=$3 AND g.subject_id=$4 AND g.effect='allow' AND (
    (g.resource_id=$2 AND g.source=$5)
    OR (r.tier IS NOT NULL AND g.resource_id<>$2 AND (g.resource_id=$1 OR g.resource_id IN (SELECT id FROM a)))
    OR ($2=$1 AND g.resource_id=$1 AND g.source IN ('tenant_identity','invitation','bootstrap')))";

impl TierChange {
    /// Check the actor's authority over every grant the change takes effect over, and read
    /// the state `finish` compares against.
    pub(super) async fn begin(
        authz: &Authorization,
        conn: &mut PgConnection,
        actor: Uuid,
        org: Uuid,
        resource: Uuid,
        subject: (&str, Uuid),
    ) -> AppResult<Self> {
        let (subject_type, subject_id) = subject;
        require_masked_authority(authz, conn, actor, org, resource, subject).await?;
        let user = if subject_type == "user" {
            let held = authz
                .evaluate_all(conn, subject_id, org, resource, ACTIONS, false)
                .await?;
            Some((subject_id, held))
        } else {
            None
        };
        let delegable = authz
            .evaluate_all(conn, actor, org, resource, ACTIONS, true)
            .await?;
        Ok(Self {
            org,
            resource,
            user,
            delegable,
            had_admin: has_admin(conn, org).await?,
        })
    }

    /// Refuse a change that took access the actor could not give from a member, or that left
    /// the organization without an admin.
    pub(super) async fn finish(
        self,
        authz: &Authorization,
        conn: &mut PgConnection,
    ) -> AppResult<()> {
        if let Some((user, before)) = &self.user {
            let after = authz
                .evaluate_all(conn, *user, self.org, self.resource, ACTIONS, false)
                .await?;
            let lowered = before.iter().zip(&after).any(|(was, is)| *was && !is);
            let beyond = before
                .iter()
                .zip(&self.delegable)
                .any(|(held, can)| *held && !can);
            if lowered && beyond {
                return Err(AppError::Forbidden);
            }
        }
        ensure_admin_remains(conn, self.org, self.had_admin).await
    }
}

/// Require the actor's authority over every grant a tier assignment of `subject` on `resource`
/// masks or replaces. Giving the tier hides those grants and removing it brings them back, so
/// both ask for it.
pub(super) async fn require_masked_authority(
    authz: &Authorization,
    conn: &mut PgConnection,
    actor: Uuid,
    org: Uuid,
    resource: Uuid,
    (subject_type, subject_id): (&str, Uuid),
) -> AppResult<()> {
    let affected = sqlx::query_as::<_, (Uuid, Vec<String>, Option<i16>)>(AFFECTED)
        .bind(org)
        .bind(resource)
        .bind(subject_type)
        .bind(subject_id)
        .bind(TIER_SOURCE)
        .fetch_all(&mut *conn)
        .await?;
    for (scope, actions, tier) in affected {
        let actions = delegated_actions(actions, tier, scope == org);
        authz
            .require_delegation_in_tx(conn, actor, org, scope, &actions)
            .await?;
    }
    Ok(())
}

/// Whether an active member holds manage_org on the organization, from any grant.
pub(super) async fn has_admin(conn: &mut PgConnection, org: Uuid) -> AppResult<bool> {
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memberships m WHERE m.org_id=$1 AND m.active AND authz_permission_valid($1,m.user_id,$1,'manage_org',false,ARRAY[]::uuid[]))")
        .bind(org)
        .fetch_one(&mut *conn)
        .await?)
}

/// Refuse a change that removed the organization's last admin.
pub(super) async fn ensure_admin_remains(
    conn: &mut PgConnection,
    org: Uuid,
    had_admin: bool,
) -> AppResult<()> {
    if had_admin && !has_admin(conn, org).await? {
        return Err(AppError::Conflict(
            "This change leaves the organization without an admin. Make another member an admin first."
                .into(),
        ));
    }
    Ok(())
}
