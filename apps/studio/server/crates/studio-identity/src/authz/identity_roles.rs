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

impl Authorization {
    /// Apply the tenant identity role through the same membership/grant authority as local policy.
    ///
    /// The account site sets a hosted member's base tier. A tier an admin set in Studio
    /// (`source='role'`) can only lower it, so it is cleared when the account-site role
    /// changes and when the person loses access to the instance.
    pub(crate) async fn synchronize_identity_role_in_tx(
        &self,
        conn: &mut PgConnection,
        org: Uuid,
        user: Uuid,
        role: Option<&str>,
    ) -> AppResult<()> {
        sqlx::query("SELECT id FROM organizations WHERE id=$1 FOR UPDATE")
            .bind(org)
            .fetch_optional(&mut *conn)
            .await?
            .ok_or(AppError::Forbidden)?;
        let active = sqlx::query_scalar::<_, bool>(
            "SELECT active FROM memberships WHERE org_id=$1 AND user_id=$2",
        )
        .bind(org)
        .bind(user)
        .fetch_optional(&mut *conn)
        .await?
        .unwrap_or(false);
        let existing=sqlx::query_scalar::<_,Option<i16>>("SELECT r.tier FROM authz_grants g JOIN authz_roles r ON r.id=g.role_id AND r.org_id=g.org_id WHERE g.org_id=$1 AND g.subject_type='user' AND g.subject_id=$2 AND g.resource_id=$1 AND g.source='tenant_identity' ORDER BY r.tier").bind(org).bind(user).fetch_all(&mut *conn).await?;
        let expected: Vec<Option<i16>> = match role {
            Some(name) => vec![Some(account_site_tier(name).ok_or(AppError::Forbidden)?)],
            None => vec![],
        };
        if existing == expected && (active || role.is_none()) {
            return Ok(());
        }
        sqlx::query("DELETE FROM authz_grants WHERE org_id=$1 AND subject_type='user' AND subject_id=$2 AND source='tenant_identity'").bind(org).bind(user).execute(&mut *conn).await?;
        // A first sign-in has no earlier role, so nothing set here can be stale yet; the same
        // role on a restored membership keeps what was set here.
        if existing != expected {
            sqlx::query("DELETE FROM authz_grants WHERE org_id=$1 AND subject_type='user' AND subject_id=$2 AND source=$3").bind(org).bind(user).bind(TIER_SOURCE).execute(&mut *conn).await?;
        }
        let Some(tier) = expected.first().copied().flatten() else {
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
