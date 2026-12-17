use super::*;
use crate::{
    auth::CurrentUser,
    settings::{Field, SafeValue, ValueKind},
};
use axum::{extract::Path, http::StatusCode};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

#[derive(sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Connection {
    id: Uuid,
    client_id: String,
    label: String,
    org_id: Uuid,
    project_id: Uuid,
    project_name: String,
    /// The further projects this connection covers that the member can read now.
    also_projects: Value,
    created_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    last_used_at: Option<DateTime<Utc>>,
    status: String,
    /// `all`, `balanced`, or `none`. A missing row is `all`, the reach before profiles.
    profile: String,
}
const PROJECTION: &str = "SELECT c.id,c.client_id,c.label,c.org_id,c.project_id,CASE WHEN authz_permission_valid(c.org_id,c.actor_id,c.project_id,'read',false,ARRAY[]::uuid[]) THEN p.name ELSE 'Unavailable project' END AS project_name,COALESCE((SELECT jsonb_agg(jsonb_build_object('id',q.id,'name',q.name) ORDER BY q.name,q.id) FROM agent_connection_projects x JOIN projects q ON q.id=x.project_id AND q.org_id=x.org_id WHERE x.connection_id=c.id AND q.archived_at IS NULL AND authz_permission_valid(c.org_id,c.actor_id,q.id,'read',false,ARRAY[]::uuid[])),'[]'::jsonb) AS also_projects,c.created_at,c.expires_at,c.last_used_at,CASE WHEN c.revoked_at IS NOT NULL THEN 'revoked' WHEN c.expires_at<=now() THEN 'expired' WHEN c.last_used_at IS NULL THEN 'pending' ELSE 'connected' END AS status,COALESCE(n.profile,'all') AS profile FROM agent_connections c JOIN projects p ON p.id=c.project_id LEFT JOIN member_notification_profiles n ON n.org_id=c.org_id AND n.member_id=c.actor_id AND n.target=c.id::text";
pub(super) async fn projection(state: &AppState, id: Uuid, actor: Uuid) -> AppResult<Connection> {
    sqlx::query_as(&format!("{PROJECTION} WHERE c.id=$1 AND c.actor_id=$2"))
        .bind(id)
        .bind(actor)
        .fetch_optional(&state.pool)
        .await?
        .ok_or(AppError::NotFound)
}
/// Studio-held internal connection used when a member delegates from Web Chief without an
/// explicit external MCP grant. Never shown in Settings > Agents and auto-renewed on use.
pub const WEB_CLIENT: &str = "studio-web";
pub const WEB_CLIENT_LABEL: &str = "Studio Web";
/// Studio-held connection for a standalone webhook added in Settings > Agents without an
/// MCP agent client. Hidden from the MCP agent list, auto-renewed while its webhook and
/// organization membership stay active, and revoked when its webhook is removed.
pub const WEBHOOK_CLIENT: &str = "webhook";

/// Connections Studio holds for the member (the Slack link, the incident hand-off, Studio Web,
/// and standalone webhooks). They act as the member, but they are not MCP clients, so the agent
/// list does not offer Revoke for them. Revoke, rename and project changes by id still work:
/// linking again and an install moving project use those routes.
const STUDIO_HELD_CLIENTS: &[&str] = &["slack", "incident-handoff", WEB_CLIENT, WEBHOOK_CLIENT];

async fn member_connections(state: &AppState, actor: Uuid) -> AppResult<Vec<Connection>> {
    let held: Vec<&str> = STUDIO_HELD_CLIENTS.to_vec();
    Ok(sqlx::query_as(&format!(
        "{PROJECTION} WHERE c.actor_id=$1 AND NOT c.client_id = ANY($2) ORDER BY c.created_at DESC LIMIT 200"
    ))
    .bind(actor)
    .bind(&held)
    .fetch_all(&state.pool)
    .await?)
}

pub(super) async fn list(
    State(state): State<AppState>,
    user: CurrentUser,
) -> AppResult<Json<Value>> {
    let rows = member_connections(&state, user.user_id).await?;
    let clients: Vec<_> = state
        .config
        .agent_oauth_clients
        .iter()
        .map(|c| json!({"clientId":c.client_id,"name":c.name,"provider":c.provider}))
        .collect();
    let mcp_url = state.config.agent_mcp_url();
    let connect_guide_url = if mcp_url.is_empty() {
        None
    } else {
        Some(studio_core::agent_connect::connect_guide_url(&mcp_url))
    };
    let browser_only_org_ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT org_id FROM member_connect_choices WHERE member_id=$1 AND choice='browser_only'",
    )
    .bind(user.user_id)
    .fetch_all(&state.pool)
    .await?;
    Ok(Json(json!({
        "connections": rows,
        "mcpUrl": mcp_url,
        "connectGuideUrl": connect_guide_url,
        "browserOnlyOrgIds": browser_only_org_ids,
        "oauthClients": clients,
        "levels": studio_core::notification_levels::connection_levels(),
    })))
}

const NAME: &str = "name";
const ADDED: &str = "addedAt";
const LAST_USED: &str = "lastUsedAt";
const STATUS: &str = "status";
const PROJECTS: &str = "projects";
const TEXT: ValueKind = ValueKind::Text { max_chars: None };

pub const SETTINGS_CONNECTION_KIND: ValueKind = ValueKind::Records {
    fields: &[
        Field {
            name: NAME,
            kind: TEXT,
        },
        Field {
            name: ADDED,
            kind: TEXT,
        },
        Field {
            name: LAST_USED,
            kind: TEXT,
        },
        Field {
            name: STATUS,
            kind: TEXT,
        },
        Field {
            name: PROJECTS,
            kind: ValueKind::Texts,
        },
    ],
};

pub async fn settings_connections(state: &AppState, grant: &Grant) -> AppResult<SafeValue> {
    let covered: std::collections::BTreeSet<_> = covered_projects(state, grant)
        .await?
        .into_iter()
        .map(|project| project.id)
        .collect();
    let rows = member_connections(state, grant.actor_id).await?;
    Ok(SafeValue::Records(
        rows.into_iter()
            .filter(|row| row.org_id == grant.org_id && row.status != "revoked")
            .map(|row| {
                let mut projects = Vec::new();
                if covered.contains(&row.project_id) {
                    projects.push(row.project_name);
                }
                for project in row.also_projects.as_array().into_iter().flatten() {
                    let Some(id) = project["id"]
                        .as_str()
                        .and_then(|id| Uuid::parse_str(id).ok())
                    else {
                        continue;
                    };
                    if covered.contains(&id)
                        && let Some(name) = project["name"].as_str()
                    {
                        projects.push(name.to_owned());
                    }
                }
                [
                    (NAME, SafeValue::Text(row.label)),
                    (ADDED, SafeValue::Text(row.created_at.to_rfc3339())),
                    (
                        LAST_USED,
                        row.last_used_at
                            .map_or(SafeValue::Absent, |time| SafeValue::Text(time.to_rfc3339())),
                    ),
                    (STATUS, SafeValue::Text(row.status)),
                    (PROJECTS, SafeValue::Many(projects)),
                ]
                .into()
            })
            .collect(),
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct BrowserOnlyChoice {
    org_id: Uuid,
    browser_only: bool,
}

/// Persists or clears the signed-in member's "Browser only" choice for an organization so the
/// sidebar "Connect your agent" affordance stays hidden across reloads and future sessions.
pub(super) async fn set_browser_only(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(input): Json<BrowserOnlyChoice>,
) -> AppResult<Json<Value>> {
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM memberships WHERE org_id=$1 AND user_id=$2 AND active)",
    )
    .bind(input.org_id)
    .bind(user.user_id)
    .fetch_one(&state.pool)
    .await?;
    if !active {
        return Err(AppError::NotFound);
    }
    if input.browser_only {
        sqlx::query(
            "INSERT INTO member_connect_choices(org_id,member_id,choice) VALUES($1,$2,'browser_only') \
             ON CONFLICT (org_id,member_id) DO UPDATE SET choice='browser_only',updated_at=now()",
        )
        .bind(input.org_id)
        .bind(user.user_id)
        .execute(&state.pool)
        .await?;
    } else {
        sqlx::query("DELETE FROM member_connect_choices WHERE org_id=$1 AND member_id=$2")
            .bind(input.org_id)
            .bind(user.user_id)
            .execute(&state.pool)
            .await?;
    }
    Ok(Json(json!({
        "orgId": input.org_id,
        "browserOnly": input.browser_only,
    })))
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Create {
    project_id: Uuid,
    /// Further projects of the same organization this connection also covers.
    #[serde(default)]
    also_project_ids: Vec<Uuid>,
    client_id: String,
    label: Option<String>,
}
pub(super) async fn create(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(input): Json<Create>,
) -> AppResult<(StatusCode, Json<Value>)> {
    if !["claude", "openai", "grok", "other"].contains(&input.client_id.as_str()) {
        return Err(AppError::Invalid("Choose a supported agent.".into()));
    }
    let label = valid_label(input.label.as_deref().unwrap_or(&input.client_id))?;
    let org = project(&state, user.user_id, input.project_id).await?;
    let grant = Grant {
        id: Uuid::new_v4(),
        actor_id: user.user_id,
        org_id: org,
        project_id: input.project_id,
        client_id: input.client_id,
    };
    let token = random()?;
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(
            &mut tx,
            grant.actor_id,
            grant.org_id,
            grant.project_id,
            "read",
        )
        .await?;
    insert(&mut tx, &grant, &label, Some(&token)).await?;
    cover(&state, &mut tx, &grant, &input.also_project_ids).await?;
    tx.commit().await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({"connection":projection(&state,grant.id,user.user_id).await?,"token":token})),
    ))
}
fn valid_label(label: &str) -> AppResult<String> {
    let label = label.trim();
    if label.is_empty() || label.len() > 120 || label.chars().any(char::is_control) {
        return Err(AppError::Invalid(
            "Connection name must be 1 to 120 characters.".into(),
        ));
    }
    Ok(label.to_owned())
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Rename {
    label: String,
}
pub(super) async fn rename(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(input): Json<Rename>,
) -> AppResult<Json<Value>> {
    let label = valid_label(&input.label)?;
    let mut tx = state.pool.begin().await?;
    let grant = sqlx::query_as::<_, Grant>("UPDATE agent_connections SET label=$3 WHERE id=$1 AND actor_id=$2 AND revoked_at IS NULL RETURNING id,actor_id,org_id,project_id,client_id")
        .bind(id).bind(user.user_id).bind(&label).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    audit(&mut tx, &grant, "agent_connection.rename").await?;
    tx.commit().await?;
    Ok(Json(
        json!({"connection":projection(&state,id,user.user_id).await?}),
    ))
}
pub(super) async fn insert(
    conn: &mut sqlx::PgConnection,
    grant: &Grant,
    label: &str,
    token: Option<&str>,
) -> AppResult<()> {
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM projects WHERE id=$1 AND org_id=$2 AND archived_at IS NULL)",
    )
    .bind(grant.project_id)
    .bind(grant.org_id)
    .fetch_one(&mut *conn)
    .await?;
    if !active {
        return Err(AppError::Forbidden);
    }
    // Actor row serializes admission across different organization/project scopes.
    sqlx::query("SELECT id FROM users WHERE id=$1 FOR UPDATE")
        .bind(grant.actor_id)
        .execute(&mut *conn)
        .await?;
    if !STUDIO_HELD_CLIENTS.contains(&grant.client_id.as_str()) {
        let held: Vec<String> = STUDIO_HELD_CLIENTS
            .iter()
            .map(|id| (*id).to_owned())
            .collect();
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM agent_connections WHERE actor_id=$1 AND NOT client_id = ANY($2) AND ((revoked_at IS NULL AND expires_at>now()) OR created_at>now()-interval '5 minutes')",
        )
        .bind(grant.actor_id)
        .bind(&held)
        .fetch_one(&mut *conn)
        .await?;
        if count >= 50 {
            return Err(AppError::Invalid(
                "Too many agent connections. Revoke an existing connection or try again later."
                    .into(),
            ));
        }
    }
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,$5,$6,$7,now()+interval '30 days')")
        .bind(grant.id).bind(grant.actor_id).bind(grant.org_id).bind(grant.project_id).bind(&grant.client_id).bind(label).bind(token.map(hash)).execute(&mut *conn).await?;
    audit(conn, grant, "agent_connection.create").await
}
/// Set the further projects a connection covers, replacing what it covered before. Each must
/// be an active project of the connection's organization that the member can read now. The
/// home project is always covered and is not stored again.
pub async fn cover(
    state: &AppState,
    conn: &mut sqlx::PgConnection,
    grant: &Grant,
    projects: &[Uuid],
) -> AppResult<()> {
    let mut wanted: Vec<Uuid> = projects
        .iter()
        .copied()
        .filter(|project| *project != grant.project_id)
        .collect();
    wanted.sort_unstable();
    wanted.dedup();
    if wanted.len() > COVERED_PROJECTS_MAX {
        return Err(AppError::Invalid(format!(
            "A connection covers at most {COVERED_PROJECTS_MAX} further projects."
        )));
    }
    let active: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM projects WHERE id=ANY($1) AND org_id=$2 AND archived_at IS NULL",
    )
    .bind(&wanted)
    .bind(grant.org_id)
    .fetch_one(&mut *conn)
    .await?;
    if active != wanted.len() as i64 {
        return Err(AppError::Invalid(
            "Choose active projects of the same organization as the connection's first project."
                .into(),
        ));
    }
    for project in &wanted {
        state
            .authz
            .check_in_tx(conn, grant.actor_id, grant.org_id, *project, "read")
            .await?;
    }
    sqlx::query(
        "DELETE FROM agent_connection_projects WHERE connection_id=$1 AND NOT project_id=ANY($2)",
    )
    .bind(grant.id)
    .bind(&wanted)
    .execute(&mut *conn)
    .await?;
    sqlx::query("INSERT INTO agent_connection_projects(connection_id,org_id,project_id) SELECT $1,$2,unnest($3::uuid[]) ON CONFLICT DO NOTHING")
        .bind(grant.id)
        .bind(grant.org_id)
        .bind(&wanted)
        .execute(&mut *conn)
        .await?;
    Ok(())
}
/// Add a project the connection's own member just created through it to what the connection
/// covers, in the creating transaction. A new project holds nothing the member had not
/// already consented to share, so no new consent is needed; an existing project is added only
/// by the member in Studio (`set_projects`). Returns false, changing nothing, when the
/// connection already covers `COVERED_PROJECTS_MAX` further projects.
pub async fn cover_created(
    state: &AppState,
    conn: &mut sqlx::PgConnection,
    connection: Uuid,
    project: Uuid,
) -> AppResult<bool> {
    let home = sqlx::query_as::<_, Grant>("SELECT id,actor_id,org_id,project_id,client_id FROM agent_connections WHERE id=$1 AND revoked_at IS NULL AND expires_at>now() FOR UPDATE")
        .bind(connection).fetch_optional(&mut *conn).await?.ok_or(AppError::Unauthorized)?;
    if home.project_id == project {
        return Ok(true);
    }
    let further: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM agent_connection_projects WHERE connection_id=$1 AND project_id<>$2",
    )
    .bind(connection)
    .bind(project)
    .fetch_one(&mut *conn)
    .await?;
    if further >= COVERED_PROJECTS_MAX as i64 {
        return Ok(false);
    }
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM projects WHERE id=$1 AND org_id=$2 AND archived_at IS NULL)",
    )
    .bind(project)
    .bind(home.org_id)
    .fetch_one(&mut *conn)
    .await?;
    if !active {
        return Err(AppError::NotFound);
    }
    state
        .authz
        .check_in_tx(conn, home.actor_id, home.org_id, project, "read")
        .await?;
    sqlx::query("INSERT INTO agent_connection_projects(connection_id,org_id,project_id) VALUES($1,$2,$3) ON CONFLICT DO NOTHING")
        .bind(connection)
        .bind(home.org_id)
        .bind(project)
        .execute(&mut *conn)
        .await?;
    audit(conn, &home, "agent_connection.projects").await?;
    Ok(true)
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Projects {
    also_project_ids: Vec<Uuid>,
}
/// The member changes which further projects their own connection covers. The home project
/// stays; a call in a project removed here is refused from its next request.
pub(super) async fn set_projects(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(input): Json<Projects>,
) -> AppResult<Json<Value>> {
    let mut tx = state.pool.begin().await?;
    let grant = sqlx::query_as::<_, Grant>("SELECT id,actor_id,org_id,project_id,client_id FROM agent_connections WHERE id=$1 AND actor_id=$2 AND revoked_at IS NULL AND expires_at>now() FOR UPDATE")
        .bind(id).bind(user.user_id).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    cover(&state, &mut tx, &grant, &input.also_project_ids).await?;
    audit(&mut tx, &grant, "agent_connection.projects").await?;
    tx.commit().await?;
    Ok(Json(
        json!({"connection":projection(&state,id,user.user_id).await?}),
    ))
}
async fn delete_profile(
    conn: &mut sqlx::PgConnection,
    org: Uuid,
    member: Uuid,
    connection: Uuid,
) -> AppResult<()> {
    sqlx::query(
        "DELETE FROM member_notification_profiles WHERE org_id=$1 AND member_id=$2 AND target=$3",
    )
    .bind(org)
    .bind(member)
    .bind(connection.to_string())
    .execute(&mut *conn)
    .await?;
    Ok(())
}

pub(super) async fn revoke(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> AppResult<StatusCode> {
    projection(&state, id, user.user_id).await?;
    // Revoke before waiting: a call holding the grant's guard (a long Chief turn, a
    // queued team delivery) must not keep the token alive or time the request out.
    let mut tx = state.pool.begin().await?;
    let grant=sqlx::query_as::<_,Grant>("UPDATE agent_connections SET revoked_at=COALESCE(revoked_at,now()),token_hash=NULL WHERE id=$1 AND actor_id=$2 RETURNING id,actor_id,org_id,project_id,client_id")
        .bind(id).bind(user.user_id).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    audit(&mut tx, &grant, "agent_connection.revoke").await?;
    delete_profile(&mut tx, grant.org_id, grant.actor_id, id).await?;
    tx.commit().await?;
    drain_revoked(&state, id).await;
    Ok(StatusCode::NO_CONTENT)
}
pub(super) async fn reconnect(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<Value>> {
    let old = projection(&state, id, user.user_id).await?;
    let grant = Grant {
        id: Uuid::new_v4(),
        actor_id: user.user_id,
        org_id: old.org_id,
        project_id: old.project_id,
        client_id: old.client_id,
    };
    let token = random()?;
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(
            &mut tx,
            grant.actor_id,
            grant.org_id,
            grant.project_id,
            "read",
        )
        .await?;
    // A new identity ensures already-open MCP sessions cannot inherit the rotated grant.
    sqlx::query("UPDATE agent_connections SET revoked_at=COALESCE(revoked_at,now()),token_hash=NULL WHERE id=$1 AND actor_id=$2")
        .bind(id).bind(user.user_id).execute(&mut *tx).await?;
    insert(&mut tx, &grant, &old.label, Some(&token)).await?;
    // The new connection covers what the old one did, where the member still may read it.
    let also: Vec<Uuid> = sqlx::query_scalar("SELECT x.project_id FROM agent_connection_projects x JOIN projects q ON q.id=x.project_id AND q.org_id=x.org_id WHERE x.connection_id=$1 AND q.archived_at IS NULL AND authz_permission_valid($2,$3,q.id,'read',false,ARRAY[]::uuid[])")
        .bind(id).bind(grant.org_id).bind(grant.actor_id).fetch_all(&mut *tx).await?;
    cover(&state, &mut tx, &grant, &also).await?;
    // The member set this connection's webhook in Studio; a new token keeps it.
    // Re-seal each row's credentials under the new grant_id AAD.
    let moved_webhooks = sqlx::query(
        "SELECT id,secret,secret_sealed,previous_secret,previous_secret_sealed,auth_header,auth_header_sealed \
         FROM mcp_event_subscriptions WHERE grant_id=$1 AND origin='studio' FOR UPDATE",
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    if !moved_webhooks.is_empty() {
        let seal_secret = studio_core::column_seal::resolve_secret(
            state.config.harness_service_secret.as_deref(),
        )?;
        let old_grant_str = id.to_string();
        let new_grant_str = grant.id.to_string();
        for row in moved_webhooks {
            let sub_id: String = row.get("id");
            let plain_secret = studio_core::column_seal::open_required_sealed(
                Some(&seal_secret),
                studio_core::column_seal::MCP_EVENT_SUBSCRIPTION_SECRET,
                &sub_id,
                &old_grant_str,
                row.get("secret"),
                row.get("secret_sealed"),
            )?;
            let plain_prev = studio_core::column_seal::open_optional_sealed(
                Some(&seal_secret),
                studio_core::column_seal::MCP_EVENT_SUBSCRIPTION_PREVIOUS_SECRET,
                &sub_id,
                &old_grant_str,
                row.get("previous_secret"),
                row.get("previous_secret_sealed"),
            )?;
            let plain_auth = studio_core::column_seal::open_optional_sealed(
                Some(&seal_secret),
                studio_core::column_seal::MCP_EVENT_SUBSCRIPTION_AUTH_HEADER,
                &sub_id,
                &old_grant_str,
                row.get("auth_header"),
                row.get("auth_header_sealed"),
            )?;
            let new_secret = studio_core::column_seal::seal_with(
                &seal_secret,
                studio_core::column_seal::MCP_EVENT_SUBSCRIPTION_SECRET,
                &sub_id,
                &new_grant_str,
                &plain_secret,
            )?;
            let new_prev = plain_prev
                .as_deref()
                .map(|v| {
                    studio_core::column_seal::seal_with(
                        &seal_secret,
                        studio_core::column_seal::MCP_EVENT_SUBSCRIPTION_PREVIOUS_SECRET,
                        &sub_id,
                        &new_grant_str,
                        v,
                    )
                })
                .transpose()?;
            let new_auth = plain_auth
                .as_deref()
                .map(|v| {
                    studio_core::column_seal::seal_with(
                        &seal_secret,
                        studio_core::column_seal::MCP_EVENT_SUBSCRIPTION_AUTH_HEADER,
                        &sub_id,
                        &new_grant_str,
                        v,
                    )
                })
                .transpose()?;
            sqlx::query(
                "UPDATE mcp_event_subscriptions \
                 SET grant_id=$1,secret=$2,secret_sealed=$3,previous_secret=NULL,previous_secret_sealed=$4,auth_header=NULL,auth_header_sealed=$5 \
                 WHERE id=$6",
            )
            .bind(grant.id)
            .bind(studio_core::column_seal::MCP_EVENT_SUBSCRIPTION_SEALED_SENTINEL)
            .bind(&new_secret)
            .bind(new_prev)
            .bind(new_auth)
            .bind(&sub_id)
            .execute(&mut *tx)
            .await?;
        }
    }
    audit(
        &mut tx,
        &Grant {
            id,
            ..grant.clone()
        },
        "agent_connection.revoke",
    )
    .await?;
    delete_profile(&mut tx, grant.org_id, grant.actor_id, id).await?;
    tx.commit().await?;
    // Like revoke: the old token already fails, so only wait a bounded time for its calls.
    drain_revoked(&state, id).await;
    Ok(Json(
        json!({"connection":projection(&state,grant.id,user.user_id).await?,"token":token}),
    ))
}

/// A connection Studio itself holds for a member, such as the Slack direct path's: it acts in
/// `project` as the member, as an MCP client would, and lists and revokes like any connection.
/// Its token is never shown, so it authenticates no client. Checks `read` on the project now.
pub async fn create_internal(
    state: &AppState,
    actor: Uuid,
    project: Uuid,
    client_id: &str,
    label: &str,
) -> AppResult<Grant> {
    let org = super::project(state, actor, project).await?;
    let grant = Grant {
        id: Uuid::new_v4(),
        actor_id: actor,
        org_id: org,
        project_id: project,
        client_id: client_id.to_owned(),
    };
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, actor, org, project, "read")
        .await?;
    insert(&mut tx, &grant, &valid_label(label)?, Some(&random()?)).await?;
    tx.commit().await?;
    Ok(grant)
}

/// Ends a connection `create_internal` made for `client_id` once Studio no longer needs it,
/// recorded as a revoke. A connection of another client, or one already ended, is left alone.
pub async fn end_internal(
    conn: &mut sqlx::PgConnection,
    id: Uuid,
    client_id: &str,
) -> AppResult<()> {
    let ended = sqlx::query_as::<_, Grant>("UPDATE agent_connections SET revoked_at=now(),token_hash=NULL WHERE id=$1 AND client_id=$2 AND revoked_at IS NULL RETURNING id,actor_id,org_id,project_id,client_id")
        .bind(id).bind(client_id).fetch_optional(&mut *conn).await?;
    if let Some(grant) = ended {
        audit(conn, &grant, "agent_connection.revoke").await?;
        delete_profile(conn, grant.org_id, grant.actor_id, grant.id).await?;
    }
    Ok(())
}

/// Extends unrevoked internal connections `create_internal` made for `client_id` once they
/// have fewer than 15 days left (or have already lapsed without being revoked), so long-lived
/// Studio feeds stay alive while their backing install is active. Revoked connections and
/// connections whose user or project is inactive are left alone.
pub async fn renew_internal(pool: &sqlx::PgPool, ids: &[Uuid], client_id: &str) -> AppResult<u64> {
    if ids.is_empty() {
        return Ok(0);
    }
    let renewed = sqlx::query(
        "UPDATE agent_connections c SET expires_at = now() + interval '30 days' \
         FROM users u, projects p \
         WHERE c.id = ANY($1) AND c.client_id = $2 \
           AND c.revoked_at IS NULL AND c.token_hash IS NOT NULL \
           AND c.expires_at < now() + interval '15 days' \
           AND u.id = c.actor_id AND u.active \
           AND p.id = c.project_id AND p.archived_at IS NULL",
    )
    .bind(ids)
    .bind(client_id)
    .execute(pool)
    .await?
    .rows_affected();
    Ok(renewed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::{Path, State};

    /// Revoke deletes the profile row whose target is that connection.
    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; uses an isolated migrated schema"]
    async fn postgres_revoke_leaves_no_profile_row_for_that_connection() -> anyhow::Result<()> {
        studio_db::test_util::isolated("connection_notification_profile", |pool| async move {
            let state = crate::auth::identity_tests::state(pool.clone()).await?;
            let owner = Uuid::new_v4();
            sqlx::query("INSERT INTO users(id,name,email) VALUES($1,'Owner',$2)")
                .bind(owner)
                .bind(format!("{owner}@example.test"))
                .execute(&pool)
                .await?;
            let org = state.authz.bootstrap_org(owner).await?;
            let project = Uuid::new_v4();
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Notify','notify')")
                .bind(project)
                .bind(org)
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) VALUES($1,$2,$1,$2,'project','{}',$3)")
                .bind(project)
                .bind(org)
                .bind(owner)
                .execute(&pool)
                .await?;
            let grant = Grant {
                id: Uuid::new_v4(),
                actor_id: owner,
                org_id: org,
                project_id: project,
                client_id: "claude".into(),
            };
            let mut tx = pool.begin().await?;
            insert(&mut tx, &grant, "Claude", Some("token")).await?;
            sqlx::query("INSERT INTO member_notification_profiles(org_id,member_id,target,profile) VALUES($1,$2,$3,'all')")
                .bind(org)
                .bind(owner)
                .bind(grant.id.to_string())
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            let listed = projection(&state, grant.id, owner).await?;
            assert_eq!(listed.profile, "all");
            let user = crate::auth::CurrentUser { user_id: owner, session_id: Uuid::new_v4() };
            revoke(State(state), user, Path(grant.id)).await?;
            let left: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM member_notification_profiles WHERE target=$1",
            )
            .bind(grant.id.to_string())
            .fetch_one(&pool)
            .await?;
            assert_eq!(left, 0);
            Ok(())
        })
        .await
    }

    /// The agent list is MCP clients. A Slack link and an incident hand-off stay out of it,
    /// and revoke by id still ends them.
    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; uses an isolated migrated schema"]
    async fn postgres_the_agent_list_hides_studio_held_connections_and_revoke_still_ends_them()
    -> anyhow::Result<()> {
        studio_db::test_util::isolated("connection_list_hides_held", |pool| async move {
            let state = crate::auth::identity_tests::state(pool.clone()).await?;
            let owner = Uuid::new_v4();
            sqlx::query("INSERT INTO users(id,name,email) VALUES($1,'Owner',$2)")
                .bind(owner)
                .bind(format!("{owner}@example.test"))
                .execute(&pool)
                .await?;
            let org = state.authz.bootstrap_org(owner).await?;
            let project = Uuid::new_v4();
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'System','system')")
                .bind(project)
                .bind(org)
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) VALUES($1,$2,$1,$2,'project','{}',$3)")
                .bind(project)
                .bind(org)
                .bind(owner)
                .execute(&pool)
                .await?;
            let mut tx = pool.begin().await?;
            let mut ids = Vec::new();
            for client in ["claude", "slack", "incident-handoff", WEB_CLIENT, WEBHOOK_CLIENT] {
                let grant = Grant {
                    id: Uuid::new_v4(),
                    actor_id: owner,
                    org_id: org,
                    project_id: project,
                    client_id: client.into(),
                };
                insert(&mut tx, &grant, client, Some(client)).await?;
                ids.push((client.to_owned(), grant.id));
            }
            tx.commit().await?;
            let user = crate::auth::CurrentUser { user_id: owner, session_id: Uuid::new_v4() };
            let listed = list(State(state.clone()), user).await?;
            let clients: Vec<String> = listed.0["connections"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["clientId"].as_str().unwrap().to_owned())
                .collect();
            assert_eq!(clients, ["claude"]);
            let slack = ids.iter().find(|(client, _)| client == "slack").unwrap().1;
            revoke(State(state), user, Path(slack)).await?;
            let ended: bool = sqlx::query_scalar(
                "SELECT revoked_at IS NOT NULL AND token_hash IS NULL FROM agent_connections WHERE id=$1",
            )
            .bind(slack)
            .fetch_one(&pool)
            .await?;
            assert!(ended);
            Ok(())
        })
        .await
    }

    /// `list` returns `connectGuideUrl` from `public_origin` and `set_browser_only` persists the
    /// member's own choice per organization while refusing other organizations.
    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; uses an isolated migrated schema"]
    async fn postgres_browser_only_choice_persists_per_member_and_refuses_other_org()
    -> anyhow::Result<()> {
        studio_db::test_util::isolated("connection_browser_only", |pool| async move {
            let state = crate::auth::identity_tests::state(pool.clone()).await?;
            let expected_guide_url = format!("{}/connect.md", state.config.origin());
            let owner = Uuid::new_v4();
            let other_owner = Uuid::new_v4();
            for (id, name) in [(owner, "Owner"), (other_owner, "Other")] {
                sqlx::query("INSERT INTO users(id,name,email) VALUES($1,$2,$3)")
                    .bind(id)
                    .bind(name)
                    .bind(format!("{id}@example.test"))
                    .execute(&pool)
                    .await?;
            }
            let org = state.authz.bootstrap_org(owner).await?;
            let other_org = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO organizations(id,name,slug) VALUES($1,'Other Org','other-org')",
            )
            .bind(other_org)
            .execute(&pool)
            .await?;
            sqlx::query("INSERT INTO memberships(org_id,user_id,active) VALUES($1,$2,true)")
                .bind(other_org)
                .bind(other_owner)
                .execute(&pool)
                .await?;
            let user = crate::auth::CurrentUser {
                user_id: owner,
                session_id: Uuid::new_v4(),
            };
            let other_user = crate::auth::CurrentUser {
                user_id: other_owner,
                session_id: Uuid::new_v4(),
            };

            let listed = list(State(state.clone()), user).await?;
            assert_eq!(listed.0["browserOnlyOrgIds"], json!([]));
            assert_eq!(listed.0["connectGuideUrl"], json!(expected_guide_url));
            assert!(listed.0.get("connectClients").is_none());

            let other_listed = list(State(state.clone()), other_user).await?;
            assert_eq!(other_listed.0["connectGuideUrl"], json!(expected_guide_url));
            assert!(other_listed.0.get("connectClients").is_none());

            let saved = set_browser_only(
                State(state.clone()),
                user,
                Json(BrowserOnlyChoice {
                    org_id: org,
                    browser_only: true,
                }),
            )
            .await?;
            assert_eq!(saved.0, json!({"orgId": org, "browserOnly": true}));
            let listed = list(State(state.clone()), user).await?;
            assert_eq!(listed.0["browserOnlyOrgIds"], json!([org]));

            let refused = set_browser_only(
                State(state.clone()),
                user,
                Json(BrowserOnlyChoice {
                    org_id: other_org,
                    browser_only: true,
                }),
            )
            .await;
            assert!(matches!(refused, Err(AppError::NotFound)));

            let cleared = set_browser_only(
                State(state.clone()),
                user,
                Json(BrowserOnlyChoice {
                    org_id: org,
                    browser_only: false,
                }),
            )
            .await?;
            assert_eq!(cleared.0, json!({"orgId": org, "browserOnly": false}));
            let listed = list(State(state), user).await?;
            assert_eq!(listed.0["browserOnlyOrgIds"], json!([]));
            Ok(())
        })
        .await
    }
}
