//! Update: brings an app Studio made (`app`) up to the manifest in this Studio version. Each
//! organization has its own app, so a manifest change reaches each app only through this: the
//! admin gives a fresh one-time provider token (never stored), Studio saves the new manifest,
//! and when it added permissions the admin allows the app again on the consent page.
use super::{
    app::{Waiting, redirect_url, wait},
    ingress::request_url,
    public_origin,
    setup::admin,
};
use crate::{
    AppState,
    error::{AppError, AppResult},
    variables::secret_store,
};
use axum::{
    Json, Router,
    extract::{Path, State},
    routing::put,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use studio_identity::auth::CurrentUser;
use uuid::Uuid;

pub fn router() -> Router<AppState> {
    Router::new().route(
        "/api/v1/admin/organizations/{org}/chat/{provider}/app/update",
        put(update),
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Update {
    config_token: String,
}

/// Saves the current manifest to the organization's app. Returns `authorizeUrl` when the
/// workspace must allow new permissions, else `null`.
async fn update(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, provider)): Path<(Uuid, String)>,
    Json(input): Json<Update>,
) -> AppResult<Json<Value>> {
    let provider = admin(&state, &user, org, &provider).await?;
    let row = sqlx::query(
        "SELECT id,app_id,client_id,client_reference,verification_reference,project_id,verified_at IS NOT NULL AS verified FROM chat_installs WHERE org_id=$1 AND provider=$2 AND revoked_at IS NULL AND app_id IS NOT NULL",
    )
    .bind(org)
    .bind(provider.as_str())
    .fetch_optional(&state.pool)
    .await?
    .ok_or_else(|| AppError::Invalid(format!(
        "Studio can update only a {} app it made. Connect again to let Studio make it.",
        provider.label()
    )))?;
    let origin = public_origin(&state);
    let redirect = redirect_url(&origin, provider);
    if !redirect.starts_with("https://") {
        return Err(AppError::Invalid(format!("{} can reach this instance only over HTTPS, so Studio cannot update the app.", provider.label())));
    }
    let app_id: String = row.get("app_id");
    let added_permissions = provider
        .update_app(&input.config_token, &app_id, &request_url(&origin, provider, org), &redirect)
        .await?;
    let install: Uuid = row.get("id");
    if !added_permissions {
        sqlx::query("UPDATE chat_installs SET app_version=$2, updated_at=now() WHERE id=$1")
            .bind(install)
            .bind(provider.app_version())
            .execute(&state.pool)
            .await?;
        tracing::info!(%org, %install, app = %app_id, "chat app updated");
        return Ok(Json(json!({ "authorizeUrl": null })));
    }
    let Some(client_reference) = row.get::<Option<String>, _>("client_reference") else {
        return Err(AppError::Invalid(format!(
            "The update added permissions, and Studio does not have this app's client secret to ask {} again. Connect again.",
            provider.label()
        )));
    };
    // New permissions need a new token from the consent page. The app's secrets are stored
    // again under the install that consent will make; the current install keeps working until then.
    let next = Uuid::new_v4();
    let client_ref = copy_secret(install, next, client_reference).await?;
    let verification_ref = match row.get::<Option<String>, _>("verification_reference") {
        Some(reference) => Some(copy_secret(install, next, reference).await?),
        None => None,
    };
    let client_id: String = row.get("client_id");
    let authorize_url = provider.authorize_url(&client_id);
    let url = wait(&state, org, provider, user.user_id, Waiting {
        install: next,
        app_id: &app_id,
        client_id: &client_id,
        client_ref: &client_ref,
        verification_ref: verification_ref.as_deref(),
        authorize_url: &authorize_url,
        project: row.get("project_id"),
        verified: row.get("verified"),
    }, &redirect)
    .await?;
    Ok(Json(json!({ "authorizeUrl": url })))
}

async fn copy_secret(from: Uuid, to: Uuid, reference: String) -> AppResult<String> {
    let value = secret_store::read(from, &reference).await?;
    secret_store::store(to, Uuid::new_v4(), &value).await
}
