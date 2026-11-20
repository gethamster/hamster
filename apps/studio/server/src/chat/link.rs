//! Linking a chat user to a member, for any provider. Studio sends the chat user a one-time link
//! privately; the member opens it while signed in to Studio, sees which chat account and
//! workspace it names, and confirms. Confirming creates the member's own agent connection for
//! the provider on the install's project, so an ask from the chat runs as that member with the
//! member's access, and revoking that connection stops it.
use crate::{
    AppState,
    agent_access,
    error::{AppError, AppResult},
};
use axum::{
    Json, Router,
    extract::{Path, State},
    routing::get,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use studio_identity::auth::CurrentUser;
use uuid::Uuid;

/// How long a link offer can be used.
const OFFER_MINUTES: i32 = 15;

pub fn router() -> Router<AppState> {
    Router::new().route("/api/v1/chat/links/{token}", get(show).post(confirm))
}

pub(super) fn digest(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

/// A one-time token: 32 random bytes, URL-safe. Only its [`digest`] is stored.
pub(super) fn one_time_token() -> AppResult<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|_| AppError::Unavailable("Studio could not make a one-time link.".into()))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// A new offer for `chat_user`, as the Studio URL to send privately. `None` when an offer
/// went out in the last two minutes, so a burst of messages sends one link.
pub(crate) async fn offer(
    state: &AppState,
    install: Uuid,
    chat_user: &str,
) -> AppResult<Option<String>> {
    let token = one_time_token()?;
    let inserted = sqlx::query(
        "INSERT INTO chat_link_offers(token_hash,install_id,external_user_id,expires_at) SELECT $1,$2,$3,now()+make_interval(mins=>$4) WHERE NOT EXISTS (SELECT 1 FROM chat_link_offers WHERE install_id=$2 AND external_user_id=$3 AND created_at>now()-interval '2 minutes')",
    )
    .bind(digest(&token))
    .bind(install)
    .bind(chat_user)
    .bind(OFFER_MINUTES)
    .execute(&state.pool)
    .await?
    .rows_affected();
    Ok((inserted == 1).then(|| {
        format!(
            "{}/#chatLink={token}",
            state.config.origin().trim_end_matches('/')
        )
    }))
}

/// The live offer, its install and the install's project, or a refusal that says what to do.
async fn live_offer(
    conn: &mut sqlx::PgConnection,
    token: &str,
    lock: bool,
) -> AppResult<sqlx::postgres::PgRow> {
    let sql = format!(
        "SELECT o.install_id,o.external_user_id,o.used_at,o.expires_at<now() AS expired,i.org_id,i.workspace_id,i.provider,i.project_id,p.name AS project_name FROM chat_link_offers o JOIN chat_installs i ON i.id=o.install_id AND i.revoked_at IS NULL LEFT JOIN projects p ON p.id=i.project_id AND p.archived_at IS NULL WHERE o.token_hash=$1{}",
        if lock { " FOR UPDATE OF o" } else { "" }
    );
    let row = sqlx::query(&sql)
        .bind(digest(token))
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(AppError::NotFound)?;
    if row.get::<Option<chrono::DateTime<chrono::Utc>>, _>("used_at").is_some()
        || row.get::<bool, _>("expired")
    {
        return Err(AppError::Conflict(
            "This link was used or has expired. Send the app a message in your chat to get a new link.".into(),
        ));
    }
    if row.get::<Option<String>, _>("project_name").is_none() {
        return Err(AppError::Conflict(
            "This chat app is not set up for a project yet. Ask an organization admin to choose one in Settings → Integrations.".into(),
        ));
    }
    Ok(row)
}

fn provider(row: &sqlx::postgres::PgRow) -> AppResult<super::Provider> {
    super::Provider::parse(row.get("provider")).ok_or(AppError::NotFound)
}

async fn show(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(token): Path<String>,
) -> AppResult<Json<Value>> {
    let mut conn = state.pool.acquire().await?;
    let row = live_offer(&mut conn, &token, false).await?;
    let (org, project): (Uuid, Uuid) = (row.get("org_id"), row.get("project_id"));
    state.authz.check(user.user_id, org, project, "read").await?;
    Ok(Json(json!({
        "provider": provider(&row)?.label(),
        "externalUserId": row.get::<String, _>("external_user_id"),
        "workspaceId": row.get::<Option<String>, _>("workspace_id"),
        "projectName": row.get::<String, _>("project_name"),
    })))
}

async fn confirm(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(token): Path<String>,
) -> AppResult<Json<Value>> {
    let (install, chat_user, project, provider) = {
        let mut conn = state.pool.acquire().await?;
        let row = live_offer(&mut conn, &token, false).await?;
        (
            row.get::<Uuid, _>("install_id"),
            row.get::<String, _>("external_user_id"),
            row.get::<Uuid, _>("project_id"),
            provider(&row)?,
        )
    };
    // Checks `read` on the project for this member; a member without it gets no connection.
    let grant =
        agent_access::create_internal(&state, user.user_id, project, provider.as_str(), provider.label()).await?;
    let mut tx = state.pool.begin().await?;
    // The offer is used once: a second confirm racing this one finds it used and stops here.
    let row = live_offer(&mut tx, &token, true).await?;
    if row.get::<Uuid, _>("install_id") != install {
        return Err(AppError::Conflict(
            "This link no longer matches the chat app. Send the app a message to get a new link.".into(),
        ));
    }
    sqlx::query("UPDATE chat_link_offers SET used_at=now() WHERE token_hash=$1")
        .bind(digest(&token))
        .execute(&mut *tx)
        .await?;
    // A chat user links to one member at a time; the earlier link's connection ends with it.
    sqlx::query("WITH ended AS (UPDATE chat_links SET revoked_at=now() WHERE install_id=$1 AND external_user_id=$2 AND revoked_at IS NULL RETURNING connection_id) UPDATE agent_connections SET revoked_at=now() WHERE id IN (SELECT connection_id FROM ended) AND revoked_at IS NULL")
        .bind(install)
        .bind(&chat_user)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,$3,$4,$5)")
        .bind(Uuid::new_v4())
        .bind(install)
        .bind(&chat_user)
        .bind(user.user_id)
        .bind(grant.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    tracing::info!(%install, provider = provider.as_str(), actor = %user.user_id, "chat user linked");
    if let Err(error) = super::worker::tell_direct(&state, install, &chat_user,
        "You are linked. Message me here, or mention me in a channel, and I will ask your team's agent.").await
    {
        tracing::warn!(%install, %error, "could not confirm the link in the chat");
    }
    Ok(Json(json!({"linked": true})))
}
