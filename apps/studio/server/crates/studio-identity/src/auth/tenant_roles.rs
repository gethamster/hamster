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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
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
/// Whether the account site sets this instance's roles through its tenant identity grants.
pub fn role_sync() -> bool {
    std::env::var("STUDIO_IDENTITY_ROLE_SYNC").ok().as_deref() == Some("true")
}
pub(super) async fn current(z: &ZitadelClient, subject: &str) -> AppResult<CurrentRole> {
    if !role_sync() {
        return Ok(CurrentRole::Unmanaged);
    }
    current_in(z, subject).await
}
/// The person's role from the tenant identity project's grants.
pub(super) async fn current_in(z: &ZitadelClient, subject: &str) -> AppResult<CurrentRole> {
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
    synchronize_for_org(s, conn, org, user, role).await
}

pub(super) async fn synchronize_for_org(
    s: &AppState,
    conn: &mut PgConnection,
    org: Uuid,
    user: Uuid,
    role: CurrentRole,
) -> AppResult<()> {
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

/// How long a confirmed tenant role is trusted before an agent call reads it again.
pub(crate) const AGENT_RECHECK: std::time::Duration = std::time::Duration::from_secs(60);

/// Whether a role read at `read` is reused rather than read again: while it is younger than
/// half of `AGENT_RECHECK`, so the request using it keeps the other half for its wait on the
/// organization row before `agent_access::rechecked_grant` checks its age.
fn reusable(read: std::time::Instant) -> bool {
    read.elapsed() < AGENT_RECHECK / 2
}

/// The strongest role any of a person's tenant identities holds.
fn strongest(roles: impl IntoIterator<Item = CurrentRole>) -> CurrentRole {
    roles
        .into_iter()
        .fold(CurrentRole::Absent, |best, role| match (best, role) {
            (CurrentRole::Admin, _) | (_, CurrentRole::Admin) => CurrentRole::Admin,
            (CurrentRole::Member, _) | (_, CurrentRole::Member) => CurrentRole::Member,
            _ => CurrentRole::Absent,
        })
}

/// Re-read a person's tenant grant before an agent token is honored. Agent
/// connections last 30 days and are not tied to a browser session, so without
/// this a grant revoked in the tenant identity would keep working through MCP.
/// A confirmed role is reused for half of [`AGENT_RECHECK`] (`reusable`) and trusted by
/// `agent_access::rechecked_grant` for all of it; a failed read refuses. Returns when the
/// role was read from the identity provider, or `None` when role sync is off, so there is no
/// tenant role to confirm.
pub(crate) async fn recheck_agent(
    s: &AppState,
    user: Uuid,
) -> AppResult<Option<std::time::Instant>> {
    use std::{collections::HashMap, sync::Mutex, time::Instant};
    // ponytail: per-process map, one entry per person who used an agent; fine for one tenant's users.
    static CHECKED: std::sync::OnceLock<Mutex<HashMap<Uuid, Instant>>> = std::sync::OnceLock::new();
    if !role_sync() {
        return Ok(None);
    }
    let checked = CHECKED.get_or_init(Default::default);
    let fresh = checked
        .lock()
        .map_err(|_| AppError::Unavailable("Tenant role check is unavailable.".into()))?
        .get(&user)
        .copied()
        .filter(|at| reusable(*at));
    if fresh.is_some() {
        return Ok(fresh);
    }
    let z = ZitadelClient::for_state(s)?;
    let org = std::env::var("STUDIO_BOOTSTRAP_ORGANIZATION_ID")
        .ok()
        .and_then(|v| Uuid::parse_str(&v).ok())
        .filter(|v| !v.is_nil())
        .ok_or_else(|| AppError::Unavailable("Tenant organization is not configured.".into()))?;
    let role = recheck_with(s, &z, org, user).await?;
    let read = Instant::now();
    if role.grants_membership() {
        checked
            .lock()
            .map_err(|_| AppError::Unavailable("Tenant role check is unavailable.".into()))?
            .insert(user, read);
    }
    Ok(Some(read))
}

/// Read every tenant identity the person has, apply the strongest role, and return it.
async fn recheck_with(
    s: &AppState,
    z: &ZitadelClient,
    org: Uuid,
    user: Uuid,
) -> AppResult<CurrentRole> {
    let subjects: Vec<String> = sqlx::query_scalar(
        "SELECT subject FROM external_identities WHERE user_id=$1 AND issuer=$2",
    )
    .bind(user)
    .bind(&z.config.issuer)
    .fetch_all(&s.pool)
    .await?;
    let mut roles = Vec::with_capacity(subjects.len());
    for subject in &subjects {
        roles.push(current_in(z, subject).await?);
    }
    let role = strongest(roles);
    let name = match role {
        CurrentRole::Admin => Some("admin"),
        CurrentRole::Member => Some("member"),
        _ => None,
    };
    let mut tx = s.pool.begin().await?;
    s.authz
        .synchronize_identity_role_in_tx(&mut tx, org, user, name)
        .await?;
    tx.commit().await?;
    Ok(role)
}

#[cfg(test)]
#[path = "tenant_roles_tests.rs"]
mod db_tests;

#[cfg(test)]
mod tests {
    use super::{AGENT_RECHECK, CurrentRole::*, reusable, strongest};
    use std::time::{Duration, Instant};

    /// A request rechecks its owner's role before its transaction and is refused inside it
    /// once the read is `AGENT_RECHECK` old (`agent_access::rechecked_grant`), after waiting
    /// for the organization row. A reused read must leave that wait time.
    #[test]
    fn a_reused_role_leaves_its_request_time_before_the_bound() {
        let now = Instant::now();
        assert!(reusable(now - (AGENT_RECHECK / 2 - Duration::from_secs(1))));
        assert!(!reusable(
            now - (AGENT_RECHECK / 2 + Duration::from_secs(1))
        ));
    }
    #[test]
    fn strongest_role_wins_and_none_is_absent() {
        assert_eq!(strongest([]), Absent);
        assert_eq!(strongest([Absent, Member]), Member);
        assert_eq!(strongest([Member, Admin, Absent]), Admin);
        assert_eq!(strongest([Absent, Absent]), Absent);
    }
}
