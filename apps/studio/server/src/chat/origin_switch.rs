//! The switch for a Slack install's origin feedback loop ([`super::origin_mirror`] out,
//! [`super::origin_reply`] in). An admin turns it off in Settings, with no deploy, to stop
//! threads posting into the Slack conversations they started from and replies there coming
//! back. On by default.
use axum::{
    Json, Router,
    extract::{Path, State},
    routing::get,
};
use serde::Deserialize;
use serde_json::{Value, json};
use studio_identity::auth::CurrentUser;
use uuid::Uuid;

use super::{setup, thread_list};
use crate::AppState;
use crate::error::AppResult;

/// Whether the install's origin feedback loop is on.
pub(crate) async fn enabled(pool: &sqlx::PgPool, install: Uuid) -> AppResult<bool> {
    Ok(sqlx::query_scalar::<_, bool>(
        "SELECT origin_feedback FROM chat_installs WHERE id=$1 AND revoked_at IS NULL",
    )
    .bind(install)
    .fetch_optional(pool)
    .await?
    .unwrap_or(false))
}

/// Admin route: read or set the switch.
pub fn router() -> Router<AppState> {
    Router::new().route(
        "/api/v1/admin/organizations/{org}/chat/{provider}/origin-feedback",
        get(show).put(set),
    )
}

#[derive(Deserialize)]
struct Input {
    enabled: bool,
}

async fn show(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, provider)): Path<(Uuid, String)>,
) -> AppResult<Json<Value>> {
    let provider = setup::admin(&state, &user, org, &provider).await?;
    let install = thread_list::active_install(&state.pool, org, provider).await?;
    Ok(Json(
        json!({"enabled": enabled(&state.pool, install).await?}),
    ))
}

async fn set(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, provider)): Path<(Uuid, String)>,
    Json(input): Json<Input>,
) -> AppResult<Json<Value>> {
    let provider = setup::admin(&state, &user, org, &provider).await?;
    let install = thread_list::active_install(&state.pool, org, provider).await?;
    sqlx::query("UPDATE chat_installs SET origin_feedback=$2, updated_at=now() WHERE id=$1")
        .bind(install)
        .bind(input.enabled)
        .execute(&state.pool)
        .await?;
    tracing::info!(%install, enabled = input.enabled, actor = %user.user_id, "Slack origin feedback switched");
    Ok(Json(json!({"enabled": input.enabled})))
}
