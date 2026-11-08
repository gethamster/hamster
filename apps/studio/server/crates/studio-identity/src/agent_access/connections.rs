use super::*;
use crate::auth::CurrentUser;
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
    created_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    last_used_at: Option<DateTime<Utc>>,
    status: String,
}
const PROJECTION: &str = "SELECT c.id,c.client_id,c.label,c.org_id,c.project_id,CASE WHEN authz_permission_valid(c.org_id,c.actor_id,c.project_id,'read',false,ARRAY[]::uuid[]) THEN p.name ELSE 'Unavailable project' END AS project_name,c.created_at,c.expires_at,c.last_used_at,CASE WHEN c.revoked_at IS NOT NULL THEN 'revoked' WHEN c.expires_at<=now() THEN 'expired' WHEN c.last_used_at IS NULL THEN 'pending' ELSE 'connected' END AS status FROM agent_connections c JOIN projects p ON p.id=c.project_id";
pub(super) async fn projection(state: &AppState, id: Uuid, actor: Uuid) -> AppResult<Connection> {
    sqlx::query_as(&format!("{PROJECTION} WHERE c.id=$1 AND c.actor_id=$2"))
        .bind(id)
        .bind(actor)
        .fetch_optional(&state.pool)
        .await?
        .ok_or(AppError::NotFound)
}
pub(super) async fn list(
    State(state): State<AppState>,
    user: CurrentUser,
) -> AppResult<Json<Value>> {
    let rows: Vec<Connection> = sqlx::query_as(&format!(
        "{PROJECTION} WHERE c.actor_id=$1 ORDER BY c.created_at DESC LIMIT 200"
    ))
    .bind(user.user_id)
    .fetch_all(&state.pool)
    .await?;
    let clients: Vec<_> = state
        .config
        .agent_oauth_clients
        .iter()
        .map(|c| json!({"clientId":c.client_id,"name":c.name,"provider":c.provider}))
        .collect();
    Ok(Json(
        json!({"connections":rows,"mcpUrl":state.config.agent_mcp_url(),"oauthClients":clients}),
    ))
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Create {
    project_id: Uuid,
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
    let count:i64=sqlx::query_scalar("SELECT count(*) FROM agent_connections WHERE actor_id=$1 AND ((revoked_at IS NULL AND expires_at>now()) OR created_at>now()-interval '5 minutes')")
        .bind(grant.actor_id).fetch_one(&mut *conn).await?;
    if count >= 50 {
        return Err(AppError::Invalid(
            "Too many agent connections. Revoke an existing connection or try again later.".into(),
        ));
    }
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,$5,$6,$7,now()+interval '30 days')")
        .bind(grant.id).bind(grant.actor_id).bind(grant.org_id).bind(grant.project_id).bind(&grant.client_id).bind(label).bind(token.map(hash)).execute(&mut *conn).await?;
    audit(conn, grant, "agent_connection.create").await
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
    // The member set this connection's webhook in Studio; a new token keeps it.
    sqlx::query(
        "UPDATE mcp_event_subscriptions SET grant_id=$1 WHERE grant_id=$2 AND origin='studio'",
    )
    .bind(grant.id)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    audit(
        &mut tx,
        &Grant {
            id,
            ..grant.clone()
        },
        "agent_connection.revoke",
    )
    .await?;
    tx.commit().await?;
    // Like revoke: the old token already fails, so only wait a bounded time for its calls.
    drain_revoked(&state, id).await;
    Ok(Json(
        json!({"connection":projection(&state,grant.id,user.user_id).await?,"token":token}),
    ))
}
