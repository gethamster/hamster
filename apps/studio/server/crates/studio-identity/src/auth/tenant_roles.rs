//! Optional projection of tenant-local identity grants into Studio-owned policy.
use super::identity::{ZitadelClient, segment};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use reqwest::Method;
use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CurrentRole {
    Unmanaged,
    Absent,
    Member,
    Admin,
}
impl CurrentRole {
    pub(super) fn grants_membership(self) -> bool {
        matches!(self, Self::Member | Self::Admin)
    }
}
pub(super) async fn current(z: &ZitadelClient, subject: &str) -> AppResult<CurrentRole> {
    if std::env::var("STUDIO_IDENTITY_ROLE_SYNC").ok().as_deref() != Some("true") {
        return Ok(CurrentRole::Unmanaged);
    }
    if z.config.project_id.is_empty() {
        return Err(AppError::Unavailable(
            "Tenant role synchronization requires an identity project.".into(),
        ));
    }
    let response=z.request(Method::POST,"/management/v1/users/grants/_search",Some(json!({"query":{"limit":100},"queries":[{"userIdQuery":{"userId":segment(subject)?}},{"projectIdQuery":{"projectId":z.config.project_id}}]}))).await?;
    let empty = Vec::new();
    let grants = response
        .get("result")
        .and_then(serde_json::Value::as_array)
        .unwrap_or(&empty);
    let mut member = false;
    for grant in grants {
        if grant["userId"] != subject
            || grant["projectId"] != z.config.project_id
            || grant["state"] != "USER_GRANT_STATE_ACTIVE"
        {
            continue;
        }
        if let Some(roles) = grant["roleKeys"].as_array() {
            if roles.iter().any(|role| role == "tenant_admin") {
                return Ok(CurrentRole::Admin);
            }
            member |= roles.iter().any(|role| role == "tenant_member");
        }
    }
    Ok(if member {
        CurrentRole::Member
    } else {
        CurrentRole::Absent
    })
}
pub(super) async fn synchronize(
    s: &AppState,
    conn: &mut PgConnection,
    user: Uuid,
    role: CurrentRole,
) -> AppResult<()> {
    if role == CurrentRole::Unmanaged {
        return Ok(());
    }
    let org = std::env::var("STUDIO_BOOTSTRAP_ORGANIZATION_ID")
        .ok()
        .and_then(|v| Uuid::parse_str(&v).ok())
        .filter(|v| !v.is_nil())
        .ok_or_else(|| AppError::Unavailable("Tenant organization is not configured.".into()))?;
    let role = match role {
        CurrentRole::Admin => Some("admin"),
        CurrentRole::Member => Some("member"),
        CurrentRole::Absent => None,
        CurrentRole::Unmanaged => return Ok(()),
    };
    s.authz
        .synchronize_identity_role_in_tx(conn, org, user, role)
        .await
}
