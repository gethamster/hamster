use super::*;
impl Authorization {
    /// Apply the tenant identity role through the same membership/grant authority as local policy.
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
        let existing=sqlx::query_scalar::<_,String>("SELECT r.name FROM authz_grants g JOIN authz_roles r ON r.id=g.role_id AND r.org_id=g.org_id WHERE g.org_id=$1 AND g.subject_type='user' AND g.subject_id=$2 AND g.resource_id=$1 AND g.source='tenant_identity' ORDER BY r.name").bind(org).bind(user).fetch_all(&mut *conn).await?;
        let expected: Vec<String> = match role {
            Some("admin") => vec![
                "Content steward".into(),
                "Organization administrator".into(),
            ],
            Some("member") => INVITED_MEMBER_ROLES.into_iter().map(String::from).collect(),
            None => vec![],
            _ => return Err(AppError::Forbidden),
        };
        // A later release writes the tier role instead. While pods of both releases run, either
        // set is current, so neither pod rewrites the other's grants.
        let tier_names: &[&str] = match role {
            Some("admin") => &["Admin"],
            Some("member") => &["Contributor"],
            _ => &[],
        };
        let current = existing == expected || (!tier_names.is_empty() && existing == tier_names);
        if current && (active || role.is_none()) {
            return Ok(());
        }
        sqlx::query("DELETE FROM authz_grants WHERE org_id=$1 AND subject_type='user' AND subject_id=$2 AND source='tenant_identity'").bind(org).bind(user).execute(&mut *conn).await?;
        if role.is_some() {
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
            for name in expected {
                self.internal_grant(conn, org, org, user, &name, "tenant_identity", false)
                    .await?;
            }
        } else {
            Self::bump_in_tx(conn, org, user, org, "identity.role.revoked", json!({})).await?;
        }
        Ok(())
    }
}
