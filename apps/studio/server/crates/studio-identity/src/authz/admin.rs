#[path = "admin_overview.rs"]
mod overview;
#[cfg(test)]
pub(super) use overview::shown_resources;
#[path = "admin_projects.rs"]
mod projects;
#[path = "admin_structure.rs"]
mod structure;
use super::{
    ACTIONS, Authorization, TIER_SOURCE,
    tier_guard::{TierChange, ensure_admin_remains, has_admin, require_masked_authority},
    tiers::{ADMIN_ONLY_ACTIONS, delegated_actions, is_tier_name},
};
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
use axum::{
    Json, Router,
    extract::{Path, State},
    routing::{get, post},
};
pub use projects::{ProjectInput, create_project_in_tx};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
pub use structure::{RenameInput, UnitInput, create_unit_in_tx, rename_in_tx};
use uuid::Uuid;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/admin/organizations/{org}", get(overview::handler))
        .route("/api/v1/admin/organizations/{org}/units", post(create_unit))
        .route(
            "/api/v1/admin/organizations/{org}/units/{resource}",
            axum::routing::put(structure::rename_unit),
        )
        .route(
            "/api/v1/admin/organizations/{org}/projects/{resource}",
            axum::routing::put(structure::rename_project),
        )
        .route(
            "/api/v1/admin/organizations/{org}/projects",
            post(projects::create),
        )
        .route(
            "/api/v1/admin/organizations/{org}/projects/{project}/connection",
            post(projects::connect),
        )
        .route(
            "/api/v1/admin/organizations/{org}/projects/{project}/archived",
            axum::routing::put(projects::set_archived),
        )
        .route(
            "/api/v1/admin/organizations/{org}/projects/{project}/access-options",
            get(overview::access_options),
        )
        .route(
            "/api/v1/admin/organizations/{org}/groups",
            post(create_group),
        )
        .route(
            "/api/v1/admin/organizations/{org}/groups/{group}/members",
            post(group_member),
        )
        .route("/api/v1/admin/organizations/{org}/roles", post(create_role))
        .route(
            "/api/v1/admin/organizations/{org}/roles/{role}",
            axum::routing::put(update_role),
        )
        .route(
            "/api/v1/admin/organizations/{org}/grants",
            post(create_grant),
        )
        .route(
            "/api/v1/admin/organizations/{org}/grants/{grant}",
            axum::routing::delete(remove_grant),
        )
        .route(
            "/api/v1/admin/organizations/{org}/resources/{resource}/access",
            get(explain).post(change_private),
        )
        .route(
            "/api/v1/admin/organizations/{org}/resources/{resource}/parent",
            post(move_resource),
        )
        .route(
            "/api/v1/admin/organizations/{org}/members/{user}",
            post(change_membership),
        )
}
async fn lock_org(conn: &mut PgConnection, org: Uuid) -> AppResult<()> {
    super::lock_organization(conn, org)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok(())
}
/// A name as people see it: trimmed, at most 200 characters, with something visible in it. The
/// joiners and direction marks that scripts and emoji need stay allowed inside it.
pub fn name(input: &str) -> AppResult<&str> {
    let n = input.trim();
    if n.is_empty() || n.chars().count() > 200 {
        return Err(AppError::Invalid(
            "Enter a name of at most 200 characters.".into(),
        ));
    }
    let hidden = |c: char| {
        c.is_control()
            || matches!(
                c,
                '\u{200B}' | '\u{2028}' | '\u{2029}' | '\u{2060}' | '\u{FEFF}'
            )
    };
    let unseen = |c: char| {
        c.is_whitespace()
            || matches!(c, '\u{AD}' | '\u{34F}' | '\u{61C}' | '\u{115F}' | '\u{1160}' | '\u{180B}'..='\u{180F}'
                | '\u{200C}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2061}'..='\u{206F}' | '\u{3164}'
                | '\u{FE00}'..='\u{FE0F}' | '\u{FFA0}' | '\u{E0000}'..='\u{E0FFF}')
    };
    if n.chars().any(hidden) || n.chars().all(unseen) {
        return Err(AppError::Invalid(
            "This name has characters that can't be seen, such as a line break. Type the name again without them.".into(),
        ));
    }
    Ok(n)
}
/// Whether another active project of the organization has this name as its name or its slug,
/// ignoring case and spaces at the ends. The caller holds `lock_org`, so two projects can't take
/// one name at once.
async fn project_name_taken(
    conn: &mut PgConnection,
    org: Uuid,
    label: &str,
    project: Option<Uuid>,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM projects WHERE org_id=$1 AND (lower(btrim(name))=lower($2) OR lower(slug)=lower($2)) AND archived_at IS NULL AND id IS DISTINCT FROM $3)",
    )
    .bind(org)
    .bind(label)
    .bind(project)
    .fetch_one(conn)
    .await?)
}
/// Refuses a taken name (`project_name_taken`). A conflict is left to mean the version is out of
/// date, so this is invalid input.
async fn unused_project_name(
    conn: &mut PgConnection,
    org: Uuid,
    label: &str,
    renamed: Option<Uuid>,
) -> AppResult<()> {
    if project_name_taken(conn, org, label, renamed).await? {
        return Err(AppError::Invalid(
            "Another project already uses this name. Choose a different name.".into(),
        ));
    }
    Ok(())
}
async fn create_unit(
    State(s): State<AppState>,
    u: CurrentUser,
    Path(org): Path<Uuid>,
    Json(input): Json<UnitInput>,
) -> AppResult<Json<Value>> {
    let mut tx = s.pool.begin().await?;
    let result = create_unit_in_tx(&s, &mut tx, u.user_id, org, input).await?;
    tx.commit().await?;
    Ok(Json(result))
}
#[derive(Deserialize)]
struct NamedInput {
    name: String,
}
async fn create_group(
    State(s): State<AppState>,
    u: CurrentUser,
    Path(org): Path<Uuid>,
    Json(input): Json<NamedInput>,
) -> AppResult<Json<Value>> {
    let mut tx = s.pool.begin().await?;
    lock_org(&mut tx, org).await?;
    s.authz
        .check_in_tx(&mut tx, u.user_id, org, org, "manage_org")
        .await?;
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO authz_groups(id,org_id,name) VALUES($1,$2,$3)")
        .bind(id)
        .bind(org)
        .bind(name(&input.name)?)
        .execute(&mut *tx)
        .await?;
    Authorization::bump_in_tx(
        &mut tx,
        org,
        u.user_id,
        org,
        "group.create",
        json!({"id":id,"name":input.name}),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(json!({"id":id})))
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GroupMemberInput {
    user_id: Uuid,
    #[serde(default)]
    remove: bool,
}
async fn group_member(
    State(s): State<AppState>,
    u: CurrentUser,
    Path((org, group)): Path<(Uuid, Uuid)>,
    Json(input): Json<GroupMemberInput>,
) -> AppResult<Json<Value>> {
    change_group_membership_as(&s, u.user_id, org, group, input.user_id, input.remove).await?;
    Ok(Json(json!({"ok":true})))
}
/// Add `user` to `group` of `org`, or remove them, as `actor`, an organization admin who can
/// delegate each role stored on the group. Settings > Groups and the actor's agent both use it.
/// A group not in `org`, or on add someone with no membership in `org`, is `NotFound`; a
/// membership already as asked changes nothing.
pub async fn change_group_membership_as(
    s: &AppState,
    actor: Uuid,
    org: Uuid,
    group: Uuid,
    user: Uuid,
    remove: bool,
) -> AppResult<()> {
    let mut tx = s.pool.begin().await?;
    lock_org(&mut tx, org).await?;
    s.authz
        .check_in_tx(&mut tx, actor, org, org, "manage_org")
        .await?;
    let group_known = "SELECT EXISTS(SELECT 1 FROM authz_groups WHERE org_id=$1 AND id=$2)";
    let group_known: bool = sqlx::query_scalar(group_known)
        .bind(org)
        .bind(group)
        .fetch_one(&mut *tx)
        .await?;
    let member = "SELECT EXISTS(SELECT 1 FROM memberships WHERE org_id=$1 AND user_id=$2)";
    let member: bool = sqlx::query_scalar(member)
        .bind(org)
        .bind(user)
        .fetch_one(&mut *tx)
        .await?;
    if !group_known || (!remove && !member) {
        return Err(AppError::NotFound);
    }
    let grants=sqlx::query("SELECT g.resource_id,r.actions,r.tier FROM authz_grants g JOIN authz_roles r ON r.org_id=g.org_id AND r.id=g.role_id WHERE g.org_id=$1 AND g.subject_type='group' AND g.subject_id=$2").bind(org).bind(group).fetch_all(&mut *tx).await?;
    for grant in grants {
        let resource: Uuid = grant.get("resource_id");
        let actions = delegated_actions(grant.get("actions"), grant.get("tier"), resource == org);
        s.authz
            .require_delegation_in_tx(&mut tx, actor, org, resource, &actions)
            .await?;
    }
    if !remove {
        // A tier the group holds reaches the new member, so it may not raise a hosted member
        // above their account-site role.
        let group_tier: Option<i16> = sqlx::query_scalar("SELECT max(r.tier) FROM authz_grants g JOIN authz_roles r ON r.org_id=g.org_id AND r.id=g.role_id WHERE g.org_id=$1 AND g.subject_type='group' AND g.subject_id=$2 AND g.effect='allow'").bind(org).bind(group).fetch_one(&mut *tx).await?;
        ensure_within_account_site(&mut tx, org, ("user", user), group_tier).await?;
    }
    let guest = "SELECT COALESCE((SELECT kind='guest' FROM memberships \
        WHERE org_id=$1 AND user_id=$2),false)";
    let guest: bool = sqlx::query_scalar(guest)
        .bind(org)
        .bind(user)
        .fetch_one(&mut *tx)
        .await?;
    if guest && !remove {
        return Err(AppError::Invalid(
            "Share artifacts with guests directly.".into(),
        ));
    }
    if !remove {
        let active: bool = sqlx::query_scalar("SELECT authz_member_valid($1,$2)")
            .bind(org)
            .bind(user)
            .fetch_one(&mut *tx)
            .await?;
        if !active {
            return Err(AppError::Forbidden);
        }
    }
    let present: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM authz_group_members WHERE org_id=$1 AND group_id=$2 AND user_id=$3)",
    )
    .bind(org)
    .bind(group)
    .bind(user)
    .fetch_one(&mut *tx)
    .await?;
    if present != remove {
        return Ok(());
    }
    if remove {
        let had_admin = has_admin(&mut tx, org).await?;
        sqlx::query(
            "DELETE FROM authz_group_members WHERE org_id=$1 AND group_id=$2 AND user_id=$3",
        )
        .bind(org)
        .bind(group)
        .bind(user)
        .execute(&mut *tx)
        .await?;
        ensure_admin_remains(&mut tx, org, had_admin).await?;
    } else {
        let add = "INSERT INTO authz_group_members(org_id,group_id,user_id) \
            VALUES($1,$2,$3) ON CONFLICT DO NOTHING";
        sqlx::query(add)
            .bind(org)
            .bind(group)
            .bind(user)
            .execute(&mut *tx)
            .await?;
    }
    Authorization::bump_in_tx(
        &mut tx,
        org,
        actor,
        org,
        "group.membership",
        json!({"groupId":group,"userId":user,"remove":remove}),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}
#[derive(Deserialize)]
struct RoleInput {
    name: String,
    actions: Vec<String>,
}
/// A custom role's name and actions. Admin rights come only from the Admin tier, so a custom
/// role cannot hold manage_access, manage_org or delegate.
fn check_role_input(input: &RoleInput) -> AppResult<()> {
    if input.name.trim().starts_with("Owner: ") || is_tier_name(input.name.trim()) {
        return Err(AppError::Invalid("This role name is reserved.".into()));
    }
    if input.actions.is_empty()
        || input.actions.len() > ACTIONS.len()
        || input.actions.iter().any(|a| !ACTIONS.contains(&a.as_str()))
    {
        return Err(AppError::Invalid("Select supported permissions.".into()));
    }
    if input
        .actions
        .iter()
        .any(|a| ADMIN_ONLY_ACTIONS.contains(&a.as_str()))
    {
        return Err(AppError::Invalid(
            "A custom role cannot include Manage access, Manage organization or Delegate permissions. Make the person an Admin instead."
                .into(),
        ));
    }
    Ok(())
}
/// A role name is unique in its organization; say so instead of a generic failure.
fn role_name_conflict(error: sqlx::Error) -> AppError {
    let taken = error
        .as_database_error()
        .is_some_and(|e| e.constraint() == Some("authz_roles_org_id_name_key"));
    if taken {
        AppError::Conflict("A role with this name already exists. Choose another name.".into())
    } else {
        error.into()
    }
}
async fn create_role(
    State(s): State<AppState>,
    u: CurrentUser,
    Path(org): Path<Uuid>,
    Json(input): Json<RoleInput>,
) -> AppResult<Json<Value>> {
    check_role_input(&input)?;
    let mut tx = s.pool.begin().await?;
    lock_org(&mut tx, org).await?;
    s.authz
        .check_in_tx(&mut tx, u.user_id, org, org, "manage_org")
        .await?;
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,$3,$4)")
        .bind(id)
        .bind(org)
        .bind(name(&input.name)?)
        .bind(&input.actions)
        .execute(&mut *tx)
        .await
        .map_err(role_name_conflict)?;
    Authorization::bump_in_tx(
        &mut tx,
        org,
        u.user_id,
        org,
        "role.create",
        json!({"id":id,"name":input.name,"actions":input.actions}),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(json!({"id":id})))
}
/// One grant of a role on a resource to a member (`user`) or a group, as Settings > Access
/// makes it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GrantInput {
    pub resource_id: Uuid,
    pub subject_type: String,
    pub subject_id: Uuid,
    pub role_id: Uuid,
    #[serde(default = "allow")]
    pub effect: String,
    #[serde(default)]
    pub delegable: bool,
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
}
fn allow() -> String {
    "allow".into()
}
async fn create_grant(
    State(s): State<AppState>,
    u: CurrentUser,
    Path(org): Path<Uuid>,
    Json(input): Json<GrantInput>,
) -> AppResult<Json<Value>> {
    Ok(Json(create_grant_as(&s, u.user_id, org, input).await?))
}
/// Grant a role as `actor`, who must be able to delegate every action of the role on the
/// resource (`require_delegation_in_tx`). Settings > Access and the actor's agent both use it.
pub async fn create_grant_as(
    s: &AppState,
    actor: Uuid,
    org: Uuid,
    input: GrantInput,
) -> AppResult<Value> {
    if !["user", "group"].contains(&input.subject_type.as_str())
        || !["allow", "deny"].contains(&input.effect.as_str())
    {
        return Err(AppError::Invalid("Invalid grant subject or effect.".into()));
    }
    if input.expires_at.is_some_and(|e| e <= chrono::Utc::now()) {
        return Err(AppError::Invalid(
            "Grant expiry must be in the future.".into(),
        ));
    }
    let mut tx = s.pool.begin().await?;
    lock_org(&mut tx, org).await?;
    let (actions, tier) = sqlx::query_as::<_, (Vec<String>, Option<i16>)>(
        "SELECT actions,tier FROM authz_roles WHERE org_id=$1 AND id=$2",
    )
    .bind(org)
    .bind(input.role_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AppError::NotFound)?;
    let actions = delegated_actions(actions, tier, input.resource_id == org);
    s.authz
        .require_delegation_in_tx(&mut tx, actor, org, input.resource_id, &actions)
        .await?;
    if let Some(tier) = tier {
        ensure_tier_target(&mut tx, org, &input).await?;
        ensure_within_account_site(
            &mut tx,
            org,
            (&input.subject_type, input.subject_id),
            Some(tier),
        )
        .await?;
    }
    let valid: bool = if input.subject_type == "user" {
        sqlx::query_scalar("SELECT authz_member_valid($1,$2)")
            .bind(org)
            .bind(input.subject_id)
            .fetch_one(&mut *tx)
            .await?
    } else {
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM authz_groups WHERE org_id=$1 AND id=$2)")
            .bind(org)
            .bind(input.subject_id)
            .fetch_one(&mut *tx)
            .await?
    };
    if !valid {
        return Err(AppError::Forbidden);
    }
    if input.subject_type == "user" {
        let guest: bool = sqlx::query_scalar(
            "SELECT kind='guest' FROM memberships WHERE org_id=$1 AND user_id=$2",
        )
        .bind(org)
        .bind(input.subject_id)
        .fetch_one(&mut *tx)
        .await?;
        if guest {
            let kind: String =
                sqlx::query_scalar("SELECT kind FROM resources WHERE org_id=$1 AND id=$2")
                    .bind(org)
                    .bind(input.resource_id)
                    .fetch_one(&mut *tx)
                    .await?;
            if ["organization", "business_unit", "project"].contains(&kind.as_str())
                || input.delegable
                || actions.iter().any(|a| {
                    !["read", "comment", "edit", "create", "review", "approve"]
                        .contains(&a.as_str())
                })
            {
                return Err(AppError::Invalid(
                    "Guests receive direct access to work artifacts only.".into(),
                ));
            }
        }
    }
    let mut expiry = input.expires_at;
    let mut requirements = actions.clone();
    requirements.push("delegate".into());
    for (requirement, delegation) in requirements
        .iter()
        .map(|a| (a.as_str(), true))
        .chain(std::iter::once(("manage_access", false)))
    {
        let ceiling:Option<chrono::DateTime<chrono::Utc>>=sqlx::query_scalar("SELECT CASE WHEN ceiling='infinity'::timestamptz THEN NULL ELSE ceiling END FROM (SELECT authz_permission_expiry($1,$2,$3,$4,$5,ARRAY[]::uuid[]) ceiling) c").bind(org).bind(actor).bind(input.resource_id).bind(requirement).bind(delegation).fetch_one(&mut *tx).await?;
        if let Some(ceiling) = ceiling
            && expiry.is_none_or(|e| e > ceiling)
        {
            expiry = Some(ceiling)
        }
    }
    let change = match tier {
        Some(_) => Some(
            TierChange::begin(
                &s.authz,
                &mut tx,
                actor,
                org,
                input.resource_id,
                (&input.subject_type, input.subject_id),
            )
            .await?,
        ),
        None => None,
    };
    let source = if change.is_some() {
        drop_tier_assignment(&mut tx, org, &input).await?;
        TIER_SOURCE
    } else {
        "explicit"
    };
    // A tier's delegation comes from the tier itself: an Admin tier always delegates within
    // its scope (authz_scope_grants), and the other tiers hold no delegate action. A tier row
    // is therefore stored as not delegable, whatever was asked.
    let delegable = input.delegable && tier.is_none();
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,delegable,expires_at,source) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)").bind(id).bind(org).bind(input.resource_id).bind(&input.subject_type).bind(input.subject_id).bind(input.role_id).bind(&input.effect).bind(delegable).bind(expiry).bind(source).execute(&mut *tx).await?;
    let mut authority = actions;
    authority.push("delegate".into());
    sqlx::query("INSERT INTO authz_grant_lineage(grant_id,org_id,issuer_id,authority_resource_id,required_actions) VALUES($1,$2,$3,$4,$5)").bind(id).bind(org).bind(actor).bind(input.resource_id).bind(authority).execute(&mut *tx).await?;
    if let Some(change) = change {
        change.finish(&s.authz, &mut tx).await?;
    }
    Authorization::bump_in_tx(
        &mut tx,
        org,
        actor,
        input.resource_id,
        "access.grant",
        json!({"id":id,"subjectId":input.subject_id,"roleId":input.role_id}),
    )
    .await?;
    tx.commit().await?;
    Ok(json!({"id":id}))
}
/// A tier is granted, never denied, and only on the organization or a project.
async fn ensure_tier_target(
    conn: &mut PgConnection,
    org: Uuid,
    input: &GrantInput,
) -> AppResult<()> {
    if input.effect != "allow" {
        return Err(AppError::Invalid("An access tier cannot be denied.".into()));
    }
    let kind: Option<String> =
        sqlx::query_scalar("SELECT kind FROM resources WHERE org_id=$1 AND id=$2")
            .bind(org)
            .bind(input.resource_id)
            .fetch_optional(&mut *conn)
            .await?;
    match kind.as_deref() {
        Some("organization" | "project") => Ok(()),
        Some(_) => Err(AppError::Invalid(
            "Give an access tier on the organization or a project.".into(),
        )),
        None => Err(AppError::NotFound),
    }
}
/// On a hosted instance the account site sets a member's base tier (its `tenant_identity`
/// grant). Studio may lower a member there, on the organization or on a project, but never
/// raise them above it. A group tier reaches every member of the group, so it stays at or
/// below the lowest base tier among them, and a group holding a tier takes in only members
/// whose base tier is at least that tier.
async fn ensure_within_account_site(
    conn: &mut PgConnection,
    org: Uuid,
    subject: (&str, Uuid),
    tier: Option<i16>,
) -> AppResult<()> {
    let (subject_type, subject_id) = subject;
    let base: Option<i16> = sqlx::query_scalar(
        "SELECT min(r.tier) FROM authz_grants g JOIN authz_roles r ON r.org_id=g.org_id AND r.id=g.role_id \
         WHERE g.org_id=$1 AND g.resource_id=$1 AND g.subject_type='user' AND g.source='tenant_identity' AND g.effect='allow' AND r.tier IS NOT NULL \
         AND (($2='user' AND g.subject_id=$3) OR ($2='group' AND g.subject_id IN (SELECT user_id FROM authz_group_members WHERE org_id=$1 AND group_id=$3)))",
    )
    .bind(org)
    .bind(subject_type)
    .bind(subject_id)
    .fetch_one(&mut *conn)
    .await?;
    match (base, tier) {
        (Some(base), Some(tier)) if tier > base => Err(AppError::Invalid(
            "The account site sets this person's highest role. Studio can only lower it. Change the role on the account site to raise it."
                .into(),
        )),
        _ => Ok(()),
    }
}
/// A subject holds one tier on a resource: the new tier replaces the earlier one.
/// `TierChange::begin` has already checked the actor's authority to remove it.
async fn drop_tier_assignment(
    conn: &mut PgConnection,
    org: Uuid,
    input: &GrantInput,
) -> AppResult<()> {
    sqlx::query("DELETE FROM authz_grants WHERE org_id=$1 AND resource_id=$2 AND subject_type=$3 AND subject_id=$4 AND source=$5")
        .bind(org)
        .bind(input.resource_id)
        .bind(&input.subject_type)
        .bind(input.subject_id)
        .bind(TIER_SOURCE)
        .execute(&mut *conn)
        .await?;
    Ok(())
}
async fn remove_grant(
    State(s): State<AppState>,
    u: CurrentUser,
    Path((org, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    remove_grant_as(&s, u.user_id, org, id).await?;
    Ok(Json(json!({"ok":true})))
}
/// Remove a grant as `actor`, who must be able to delegate every action of its role on its
/// resource. Settings > Access and the actor's agent both use it.
pub async fn remove_grant_as(s: &AppState, actor: Uuid, org: Uuid, id: Uuid) -> AppResult<()> {
    let mut tx = s.pool.begin().await?;
    lock_org(&mut tx, org).await?;
    let row=sqlx::query("SELECT g.resource_id,g.subject_type,g.subject_id,g.source,r.actions,r.tier FROM authz_grants g JOIN authz_roles r ON r.org_id=g.org_id AND r.id=g.role_id WHERE g.org_id=$1 AND g.id=$2").bind(org).bind(id).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    let resource = row.get("resource_id");
    let actions = delegated_actions(row.get("actions"), row.get("tier"), resource == org);
    s.authz
        .require_delegation_in_tx(&mut tx, actor, org, resource, &actions)
        .await?;
    // Removing a tier assignment brings back the grants it masked or replaced.
    if row.get::<String, _>("source") == TIER_SOURCE {
        let subject_type: String = row.get("subject_type");
        let subject = (subject_type.as_str(), row.get("subject_id"));
        require_masked_authority(&s.authz, &mut tx, actor, org, resource, subject).await?;
    }
    let had_admin = has_admin(&mut tx, org).await?;
    sqlx::query("DELETE FROM authz_grants WHERE org_id=$1 AND id=$2")
        .bind(org)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    ensure_admin_remains(&mut tx, org, had_admin).await?;
    Authorization::bump_in_tx(
        &mut tx,
        org,
        actor,
        resource,
        "access.revoke",
        json!({"id":id}),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}
async fn explain(
    State(s): State<AppState>,
    u: CurrentUser,
    Path((org, resource)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    let mut tx = s.pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    let scope_actions = s
        .authz
        .access_actions_in_tx(&mut tx, u.user_id, org, resource)
        .await?;
    let resource_data=sqlx::query_scalar::<_,Value>("SELECT jsonb_build_object('id',id,'parentId',parent_id,'private',private,'kind',kind) FROM resources WHERE org_id=$1 AND id=$2").bind(org).bind(resource).fetch_one(&mut *tx).await?;
    let grant_rows=sqlx::query_as::<_,(Value,Uuid,Vec<String>)>("WITH RECURSIVE a AS(SELECT id,parent_id,0 AS depth,ARRAY[id] AS seen FROM resources WHERE org_id=$1 AND id=$2 UNION ALL SELECT p.id,p.parent_id,a.depth+1,a.seen||p.id FROM resources p JOIN a ON p.id=a.parent_id WHERE p.org_id=$1 AND NOT p.id=ANY(a.seen) AND a.depth<128) SELECT to_jsonb(g)||jsonb_build_object('roleName',r.name,'actions',r.actions,'depth',a.depth,'subjectName',COALESCE(subject_user.name,subject_group.name,'Former member'),'scopeName',CASE WHEN authz_permission_valid($1,$3,scope.id,'read',false,ARRAY[]::uuid[]) OR authz_permission_valid($1,$3,scope.id,'manage_access',false,ARRAY[]::uuid[]) THEN COALESCE(scope.data->>'title',scope_thread.title,scope_project.name,scope_unit.name,scope_org.name,initcap(replace(scope.kind,'_',' '))) ELSE 'Restricted resource' END),g.resource_id,r.actions FROM a JOIN authz_grants g ON g.org_id=$1 AND g.resource_id=a.id JOIN authz_roles r ON r.org_id=g.org_id AND r.id=g.role_id LEFT JOIN users subject_user ON g.subject_type='user' AND subject_user.id=g.subject_id LEFT JOIN authz_groups subject_group ON g.subject_type='group' AND subject_group.id=g.subject_id AND subject_group.org_id=g.org_id LEFT JOIN resources scope ON scope.id=a.id LEFT JOIN workspace_threads scope_thread ON scope_thread.id=scope.id LEFT JOIN projects scope_project ON scope_project.id=scope.id LEFT JOIN business_units scope_unit ON scope_unit.id=scope.id LEFT JOIN organizations scope_org ON scope_org.id=scope.id").bind(org).bind(resource).bind(u.user_id).fetch_all(&mut *tx).await?;
    let mut grants = Vec::with_capacity(grant_rows.len());
    for (mut grant, scope, actions) in grant_rows {
        grant["canRevoke"] = json!(
            scope == resource && scope_actions.can_delegate(actions.iter().map(String::as_str))
        );
        grants.push(grant);
    }
    let can_change_inheritance = scope_actions.can_delegate(
        ACTIONS
            .iter()
            .copied()
            .filter(|action| *action != "manage_org"),
    );
    let effective: Vec<&str> = ACTIONS
        .iter()
        .copied()
        .filter(|action| scope_actions.allows(action))
        .collect();
    tx.commit().await?;
    Ok(Json(
        json!({"resource":resource_data,"grants":grants,"effectiveActions":effective,"canChangeInheritance":can_change_inheritance}),
    ))
}
#[derive(Deserialize)]
struct PrivateInput {
    private: bool,
}
async fn change_private(
    State(s): State<AppState>,
    u: CurrentUser,
    Path((org, resource)): Path<(Uuid, Uuid)>,
    Json(input): Json<PrivateInput>,
) -> AppResult<Json<Value>> {
    let mut tx = s.pool.begin().await?;
    lock_org(&mut tx, org).await?;
    let actions: Vec<String> = ACTIONS
        .iter()
        .filter(|a| **a != "manage_org")
        .map(|a| a.to_string())
        .collect();
    s.authz
        .require_delegation_in_tx(&mut tx, u.user_id, org, resource, &actions)
        .await?;
    sqlx::query("UPDATE resources SET private=$3,version=version+1 WHERE org_id=$1 AND id=$2")
        .bind(org)
        .bind(resource)
        .bind(input.private)
        .execute(&mut *tx)
        .await?;
    Authorization::bump_in_tx(
        &mut tx,
        org,
        u.user_id,
        resource,
        "access.inheritance",
        json!({"private":input.private}),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(json!({"ok":true})))
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ParentInput {
    parent_id: Uuid,
}
async fn move_resource(
    State(s): State<AppState>,
    u: CurrentUser,
    Path((org, resource)): Path<(Uuid, Uuid)>,
    Json(input): Json<ParentInput>,
) -> AppResult<Json<Value>> {
    let mut tx = s.pool.begin().await?;
    lock_org(&mut tx, org).await?;
    let actions: Vec<String> = ACTIONS
        .iter()
        .filter(|a| **a != "manage_org")
        .map(|a| a.to_string())
        .collect();
    s.authz
        .require_delegation_in_tx(&mut tx, u.user_id, org, resource, &actions)
        .await?;
    s.authz
        .require_delegation_in_tx(&mut tx, u.user_id, org, input.parent_id, &actions)
        .await?;
    let kind: String = sqlx::query_scalar("SELECT kind FROM resources WHERE org_id=$1 AND id=$2")
        .bind(org)
        .bind(resource)
        .fetch_one(&mut *tx)
        .await?;
    let parent_kind: String =
        sqlx::query_scalar("SELECT kind FROM resources WHERE org_id=$1 AND id=$2")
            .bind(org)
            .bind(input.parent_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(AppError::NotFound)?;
    // Work under a private conversation, or its sandbox, would be out of every admin's reach.
    let in_conversation: bool = sqlx::query_scalar(
        "WITH RECURSIVE up AS (\
           SELECT id,parent_id,kind FROM resources WHERE org_id=$1 AND id=$2 \
           UNION SELECT r.id,r.parent_id,r.kind FROM resources r JOIN up ON r.id=up.parent_id \
           WHERE r.org_id=$1\
         ) SELECT EXISTS(SELECT 1 FROM up WHERE kind='conversation')",
    )
    .bind(org)
    .bind(input.parent_id)
    .fetch_one(&mut *tx)
    .await?;
    if kind == "organization"
        || in_conversation
        || ((kind == "business_unit" || kind == "project")
            && !["organization", "business_unit"].contains(&parent_kind.as_str()))
    {
        return Err(AppError::Invalid("Invalid security parent.".into()));
    }
    if kind == "business_unit" || kind == "project" {
        s.authz
            .check_in_tx(&mut tx, u.user_id, org, org, "manage_org")
            .await?;
    } else {
        let old_project: Option<Uuid> =
            sqlx::query_scalar("SELECT project_id FROM resources WHERE org_id=$1 AND id=$2")
                .bind(org)
                .bind(resource)
                .fetch_one(&mut *tx)
                .await?;
        let new_project: Option<Uuid> =
            sqlx::query_scalar("SELECT project_id FROM resources WHERE org_id=$1 AND id=$2")
                .bind(org)
                .bind(input.parent_id)
                .fetch_one(&mut *tx)
                .await?;
        if old_project != new_project {
            return Err(AppError::Invalid(
                "Move work between projects through a project transfer.".into(),
            ));
        }
    }
    sqlx::query("UPDATE resources SET parent_id=$3,version=version+1 WHERE org_id=$1 AND id=$2")
        .bind(org)
        .bind(resource)
        .bind(input.parent_id)
        .execute(&mut *tx)
        .await?;
    if kind == "business_unit" {
        sqlx::query("UPDATE business_units SET parent_id=$3 WHERE org_id=$1 AND id=$2")
            .bind(org)
            .bind(resource)
            .bind(if parent_kind == "organization" {
                None
            } else {
                Some(input.parent_id)
            })
            .execute(&mut *tx)
            .await?;
    }
    if kind == "project" {
        sqlx::query("UPDATE projects SET unit_id=$3 WHERE org_id=$1 AND id=$2")
            .bind(org)
            .bind(resource)
            .bind(if parent_kind == "organization" {
                None
            } else {
                Some(input.parent_id)
            })
            .execute(&mut *tx)
            .await?;
    }
    Authorization::bump_in_tx(
        &mut tx,
        org,
        u.user_id,
        resource,
        "resource.move",
        json!({"parentId":input.parent_id}),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(json!({"ok":true})))
}
#[derive(Deserialize)]
struct MembershipInput {
    active: bool,
}
async fn change_membership(
    State(s): State<AppState>,
    u: CurrentUser,
    Path((org, user)): Path<(Uuid, Uuid)>,
    Json(input): Json<MembershipInput>,
) -> AppResult<Json<Value>> {
    change_membership_as(&s, u.user_id, org, user, input.active).await?;
    Ok(Json(json!({"ok":true})))
}
/// An admin's refused restore. It names nothing the person has access to.
pub const RESTORE_REFUSED: &str = "You cannot restore this person. They have access that you cannot give, for example to a private project. Ask another admin to restore them.";
/// A suspension that would end the acting admin's own role, which they could not undo.
const OWN_ROLE_REFUSED: &str = "You cannot suspend this person. Your own admin role depends on theirs, so you would lose it too. Ask another admin to suspend them.";
/// Suspend or restore `user`'s membership as `actor`, an organization admin. Restoring also
/// needs delegation of the access it gives back (`RESTORABLE`), and a suspension must leave
/// `actor` an admin. Settings > People, the identity API and the actor's agent all use it.
/// Someone who is not a member of `org` is `NotFound`; a membership already as asked changes
/// nothing, and is answered before the member's access is looked at, so the answer tells
/// nothing about it.
pub async fn change_membership_as(
    s: &AppState,
    actor: Uuid,
    org: Uuid,
    user: Uuid,
    active: bool,
) -> AppResult<()> {
    let mut tx = s.pool.begin().await?;
    if !active {
        crate::chat_links::lock_member(&mut tx, org, user).await?;
    }
    lock_org(&mut tx, org).await?;
    s.authz
        .check_in_tx(&mut tx, actor, org, org, "manage_org")
        .await?;
    let current: Option<bool> =
        sqlx::query_scalar("SELECT active FROM memberships WHERE org_id=$1 AND user_id=$2")
            .bind(org)
            .bind(user)
            .fetch_optional(&mut *tx)
            .await?;
    match current {
        None => return Err(AppError::NotFound),
        Some(current) if current == active => return Ok(()),
        Some(_) => {}
    }
    if active {
        let delegates = require_restore_delegation(&mut tx, actor, org, user).await;
        delegates.map_err(|error| match error {
            AppError::Forbidden => AppError::ForbiddenBecause(RESTORE_REFUSED.into()),
            error => error,
        })?;
    }
    set_membership_active(&mut tx, actor, org, user, active).await?;
    tx.commit().await?;
    Ok(())
}
/// What an accepted invitation did to its member's suspension.
pub(crate) enum InvitedRestore {
    /// The membership was not suspended before the invitation was issued.
    Untouched,
    Restored,
    /// The invitation's sender may not restore the member, for the logged reason.
    Refused(&'static str),
}
/// Restores `user`'s membership of `org`, in the caller's transaction, when invitation
/// `invitation` was issued after the suspension, as `sender` restoring them from People
/// would: the same checks and audit entry. The check and the restore hold the organization
/// lock that People's suspend and restore take, so neither can come between them.
pub(crate) async fn restore_invited_in_tx(
    s: &AppState,
    tx: &mut PgConnection,
    invitation: Uuid,
    sender: Uuid,
    org: Uuid,
    user: Uuid,
) -> AppResult<InvitedRestore> {
    lock_org(&mut *tx, org).await?;
    let suspended_before: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM memberships m JOIN identity_invitations i \
         ON i.org_id=m.org_id WHERE i.id=$1 AND m.user_id=$2 AND NOT m.active \
         AND m.suspended_at<i.issued_at)",
    )
    .bind(invitation)
    .bind(user)
    .fetch_one(&mut *tx)
    .await?;
    if !suspended_before {
        return Ok(InvitedRestore::Untouched);
    }
    let manages = s
        .authz
        .check_in_tx(&mut *tx, sender, org, org, "manage_org")
        .await;
    if let Err(AppError::Forbidden) = manages {
        return Ok(InvitedRestore::Refused(
            "sender may not manage the organization",
        ));
    }
    manages?;
    let delegates = require_restore_delegation(&mut *tx, sender, org, user).await;
    if let Err(AppError::Forbidden) = delegates {
        return Ok(InvitedRestore::Refused(
            "sender may not pass on the member's access",
        ));
    }
    delegates?;
    set_membership_active(&mut *tx, sender, org, user, true).await?;
    Ok(InvitedRestore::Restored)
}
/// Whether `$3` may delegate the access that restoring `$2` in organization `$1` gives back:
/// each live grant to them or their groups, as `require_delegation_in_tx` asks it, except that
/// an archived project counts as an open one. The automatic owner grants on a private
/// conversation the member created are left out: nobody else gave them, and no admin could.
/// An unknown answer refuses. It takes no lock, so run it under `lock_org`.
const RESTORABLE: &str = "WITH held AS MATERIALIZED (\
   SELECT DISTINCT g.resource_id,g.role_id FROM authz_grants g \
   JOIN resources res ON res.org_id=g.org_id AND res.id=g.resource_id \
   WHERE g.org_id=$1 AND (g.expires_at IS NULL OR g.expires_at>now()) \
   AND (g.subject_type='user' AND g.subject_id=$2 OR g.subject_type='group' AND g.subject_id IN \
     (SELECT gm.group_id FROM authz_group_members gm WHERE gm.org_id=$1 AND gm.user_id=$2)) \
   AND (g.subject_type='user' AND g.source IN ('owner_authored','owner_cap','owner_delegate') \
     AND res.kind='conversation' AND res.private AND res.creator_id=$2) IS NOT TRUE\
 ), needed AS MATERIALIZED (\
   SELECT DISTINCT h.resource_id,n.action,n.delegation FROM held h \
   JOIN authz_roles r ON r.org_id=$1 AND r.id=h.role_id CROSS JOIN LATERAL (\
     SELECT a AS action,true AS delegation FROM unnest(r.actions) a \
     WHERE NOT (a='manage_org' AND r.tier IS NOT NULL AND h.resource_id<>$1) \
     UNION ALL VALUES ('delegate',true),('manage_access',false)) n\
 ) SELECT NOT EXISTS(SELECT 1 FROM needed WHERE \
   authz_permission_valid($1,$3,resource_id,action,delegation,ARRAY[]::uuid[]) IS NOT TRUE)";

/// `Forbidden` unless `actor` may give back what restoring `user` gives back (`RESTORABLE`).
async fn require_restore_delegation(
    tx: &mut PgConnection,
    actor: Uuid,
    org: Uuid,
    user: Uuid,
) -> AppResult<()> {
    let restorable: bool = sqlx::query_scalar(RESTORABLE)
        .bind(org)
        .bind(user)
        .bind(actor)
        .fetch_one(&mut *tx)
        .await?;
    restorable.then_some(()).ok_or(AppError::Forbidden)
}
/// Suspends or restores a membership that is not yet as asked, keeping an admin and writing
/// the `membership.status` audit entry.
async fn set_membership_active(
    tx: &mut PgConnection,
    actor: Uuid,
    org: Uuid,
    user: Uuid,
    active: bool,
) -> AppResult<()> {
    let had_admin = has_admin(&mut *tx, org).await?;
    sqlx::query(SET_MEMBERSHIP_ACTIVE)
        .bind(org)
        .bind(user)
        .bind(active)
        .execute(&mut *tx)
        .await?;
    ensure_admin_remains(&mut *tx, org, had_admin).await?;
    if !active {
        // A role that `user` gave, directly or through others, ends with their membership. The
        // last-admin rule above also counts someone who is an admin again only once `user` is
        // gone, so the way out can first need a second, independent admin.
        let keeps_role: bool = sqlx::query_scalar(
            "SELECT authz_permission_valid($1,$2,$1,'manage_org',false,ARRAY[]::uuid[])",
        )
        .bind(org)
        .bind(actor)
        .fetch_one(&mut *tx)
        .await?;
        if !keeps_role {
            return Err(AppError::Invalid(OWN_ROLE_REFUSED.into()));
        }
        crate::chat_links::end_suspended(&mut *tx, org, user).await?;
    }
    Authorization::bump_in_tx(
        &mut *tx,
        org,
        actor,
        org,
        "membership.status",
        json!({"userId":user,"active":active}),
    )
    .await
}
/// Sets a membership's `active` (`$3`), stamping when it was suspended and clearing that on
/// restore. An accepted invitation restores only a suspension from before it was issued.
const SET_MEMBERSHIP_ACTIVE: &str = "UPDATE memberships SET active=$3,\
    suspended_at=CASE WHEN $3 THEN NULL WHEN active THEN now() ELSE suspended_at END \
    WHERE org_id=$1 AND user_id=$2";

async fn update_role(
    State(s): State<AppState>,
    u: CurrentUser,
    Path((org, role)): Path<(Uuid, Uuid)>,
    Json(input): Json<RoleInput>,
) -> AppResult<Json<Value>> {
    check_role_input(&input)?;
    let mut tx = s.pool.begin().await?;
    lock_org(&mut tx, org).await?;
    s.authz
        .check_in_tx(&mut tx, u.user_id, org, org, "manage_org")
        .await?;
    let row = sqlx::query("SELECT actions,builtin FROM authz_roles WHERE org_id=$1 AND id=$2")
        .bind(org)
        .bind(role)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(AppError::NotFound)?;
    if row.get::<bool, _>("builtin") {
        return Err(AppError::Invalid(
            "Built-in roles cannot be changed.".into(),
        ));
    }
    let mut ceiling = row.get::<Vec<String>, _>("actions");
    super::admin_policy::ensure_role_change_in_tx(&mut tx, org, role, &ceiling, &input.actions)
        .await?;
    ceiling.extend(input.actions.iter().cloned());
    ceiling.sort();
    ceiling.dedup();
    let resources = sqlx::query_scalar::<_, Uuid>(
        "SELECT DISTINCT resource_id FROM authz_grants WHERE org_id=$1 AND role_id=$2",
    )
    .bind(org)
    .bind(role)
    .fetch_all(&mut *tx)
    .await?;
    for resource in resources {
        s.authz
            .require_delegation_in_tx(&mut tx, u.user_id, org, resource, &ceiling)
            .await?;
    }
    sqlx::query("UPDATE authz_roles SET name=$3,actions=$4 WHERE org_id=$1 AND id=$2")
        .bind(org)
        .bind(role)
        .bind(name(&input.name)?)
        .bind(&input.actions)
        .execute(&mut *tx)
        .await
        .map_err(role_name_conflict)?;
    Authorization::bump_in_tx(
        &mut tx,
        org,
        u.user_id,
        org,
        "role.update",
        json!({"id":role,"name":input.name,"actions":input.actions}),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(json!({"id":role})))
}

#[cfg(test)]
mod name_tests {
    use super::name;

    #[test]
    fn names_count_characters_and_need_something_visible() {
        for good in ["é".repeat(200), "👩‍💻 ❤️".into(), "می‌خواهم".into()] {
            assert_eq!(name(&good).unwrap(), good);
        }
        let long = "é".repeat(201);
        for bad in [
            "",
            "  ",
            &long,
            "a\nb",
            "a\0b",
            "Plat\u{200B}form",
            "\u{200D}\u{FE0F}",
            "\u{3164}",
        ] {
            assert!(name(bad).is_err(), "{bad:?}");
        }
    }
}
