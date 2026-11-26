use super::*;

/// The tier the account site's role gives on a hosted instance: admin is Admin, member is
/// Contributor.
pub(crate) fn account_site_tier(role: &str) -> Option<i16> {
    match role {
        "admin" => Some(ADMIN_TIER),
        "member" => Some(CONTRIBUTOR_TIER),
        _ => None,
    }
}

/// Removes the Studio-set tiers (`$3`) of user `$2` that no longer fit instance `$1`. The base
/// is the highest of the account-site tier `$4` and the person's unexpired invitation,
/// first-owner (`bootstrap`) and ownership (`owner`) grants, counting only grants on the
/// instance itself (`ensure_within_account_site` caps at the account-site tier alone, on
/// purpose); a tier above the base goes, and every tier goes when there is no base. A raise
/// above the previous account-site tier `$5`, or above the kept grants when there was none,
/// also removes a tier on the instance itself at or below that previous ceiling.
const STALE_STUDIO_TIERS: &str = "WITH kept AS (
    SELECT max(kept_role.tier) AS tier FROM authz_grants kept_grant
    JOIN authz_roles kept_role
      ON kept_role.org_id=kept_grant.org_id AND kept_role.id=kept_grant.role_id
    WHERE kept_grant.org_id=$1 AND kept_grant.resource_id=$1
    AND kept_grant.subject_type='user' AND kept_grant.subject_id=$2
    AND kept_grant.effect='allow'
    AND (kept_grant.expires_at IS NULL OR kept_grant.expires_at>now())
    AND kept_grant.source IN ('invitation','bootstrap','owner')
  ), ceiling AS (SELECT kept.tier AS kept, COALESCE($5::smallint, kept.tier) AS previous FROM kept)
  DELETE FROM authz_grants g USING authz_roles r, ceiling
  WHERE g.org_id=$1 AND g.subject_type='user' AND g.subject_id=$2 AND g.source=$3
  AND r.org_id=g.org_id AND r.id=g.role_id
  AND ((r.tier<=GREATEST($4::smallint, ceiling.kept)) IS NOT TRUE
    OR (g.resource_id=$1 AND $4::smallint>ceiling.previous AND r.tier<=ceiling.previous))";

impl Authorization {
    /// Apply the tenant identity role through the same membership/grant authority as local policy.
    ///
    /// The account site sets a hosted member's account-site tier. When it changes, a tier an
    /// admin set in Studio (`source='role'`) stays only while it is no higher than the base:
    /// the highest of the account-site tier and the person's invitation, first-owner and
    /// ownership grants, counting only grants on the instance itself. A raise also removes a
    /// tier set on the instance itself at or below the previous account-site tier, or at or
    /// below those kept grants when there was no account-site tier before.
    pub(crate) async fn synchronize_identity_role_in_tx(
        &self,
        conn: &mut PgConnection,
        org: Uuid,
        user: Uuid,
        role: Option<&str>,
    ) -> AppResult<()> {
        let expected: Vec<Option<i16>> = match role {
            Some(name) => vec![Some(account_site_tier(name).ok_or(AppError::Forbidden)?)],
            None => vec![],
        };
        // Every signed-in browser request comes here. The organization row lock serializes
        // all authorization changes of the instance, so it is taken only when the role
        // changed; an unchanged role is read without it and waits behind nobody.
        sqlx::query("SELECT id FROM organizations WHERE id=$1")
            .bind(org)
            .fetch_optional(&mut *conn)
            .await?
            .ok_or(AppError::Forbidden)?;
        if role_current(conn, org, user, role, &expected)
            .await?
            .is_none()
        {
            return Ok(());
        }
        sqlx::query("SELECT id FROM organizations WHERE id=$1 FOR UPDATE")
            .bind(org)
            .fetch_optional(&mut *conn)
            .await?
            .ok_or(AppError::Forbidden)?;
        // Read again under the lock: another request may have applied the same change.
        let Some(existing) = role_current(conn, org, user, role, &expected).await? else {
            return Ok(());
        };
        sqlx::query("DELETE FROM authz_grants WHERE org_id=$1 AND subject_type='user' AND subject_id=$2 AND source='tenant_identity'").bind(org).bind(user).execute(&mut *conn).await?;
        let tier = expected.first().copied().flatten();
        let previous = existing.last().copied().flatten();
        // The same role on a restored membership keeps every tier set here.
        if existing != expected {
            sqlx::query(STALE_STUDIO_TIERS)
                .bind(org)
                .bind(user)
                .bind(TIER_SOURCE)
                .bind(tier)
                .bind(previous)
                .execute(&mut *conn)
                .await?;
        }

        let Some(tier) = tier else {
            return Self::bump_in_tx(conn, org, user, org, "identity.role.revoked", json!({}))
                .await;
        };
        sqlx::query("INSERT INTO memberships(org_id,user_id,active) VALUES($1,$2,true) ON CONFLICT(org_id,user_id) DO NOTHING").bind(org).bind(user).execute(&mut *conn).await?;
        let active: bool =
            sqlx::query_scalar("SELECT active FROM memberships WHERE org_id=$1 AND user_id=$2")
                .bind(org)
                .bind(user)
                .fetch_one(&mut *conn)
                .await?;
        if !active {
            return Ok(());
        }
        self.internal_tier_grant(conn, org, org, user, tier, "tenant_identity", false)
            .await
    }
}

/// The person's tenant-identity tiers when they differ from `expected` (or the membership
/// needs restoring), else `None`: nothing to change.
async fn role_current(
    conn: &mut PgConnection,
    org: Uuid,
    user: Uuid,
    role: Option<&str>,
    expected: &[Option<i16>],
) -> AppResult<Option<Vec<Option<i16>>>> {
    let active = sqlx::query_scalar::<_, bool>(
        "SELECT active FROM memberships WHERE org_id=$1 AND user_id=$2",
    )
    .bind(org)
    .bind(user)
    .fetch_optional(&mut *conn)
    .await?
    .unwrap_or(false);
    let existing=sqlx::query_scalar::<_,Option<i16>>("SELECT r.tier FROM authz_grants g JOIN authz_roles r ON r.id=g.role_id AND r.org_id=g.org_id WHERE g.org_id=$1 AND g.subject_type='user' AND g.subject_id=$2 AND g.resource_id=$1 AND g.source='tenant_identity' ORDER BY r.tier").bind(org).bind(user).fetch_all(&mut *conn).await?;
    Ok((existing != expected || !(active || role.is_none())).then_some(existing))
}
