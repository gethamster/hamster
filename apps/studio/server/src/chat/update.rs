//! Update: brings an app Studio made (`app`) up to the manifest in this Studio version. Each
//! organization has its own app, so a manifest change reaches each app only through this: the
//! admin gives a fresh one-time provider token (never stored), Studio saves the new manifest,
//! and when it added permissions the admin allows the app again on the consent page.
use super::{
    app::{Waiting, wait},
    setup::{admin, revoke_secrets},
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
    /// The provider's one-time token for changing apps (Slack: an app configuration token).
    provider_token: String,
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
        "Hamster can update only a {} app it made. Connect again to let Hamster make it.",
        provider.label()
    )))?;
    let address = super::AppAddress::of(&state, provider, org);
    let redirect = address.redirect_url.clone();
    if !redirect.starts_with("https://") {
        return Err(AppError::Invalid(format!(
            "{} can reach this instance only over HTTPS, so Hamster cannot update the app.",
            provider.label()
        )));
    }
    let app_id: String = row.get("app_id");
    let added_permissions = provider
        .update_app(&input.provider_token, &app_id, &address)
        .await?;
    let install: Uuid = row.get("id");
    if !added_permissions {
        if mark_current(
            &state.pool,
            install,
            org,
            provider.as_str(),
            provider.app_version(),
        )
        .await?
        {
            super::slack::update_notice::settle_soon(
                &state,
                provider,
                install,
                provider.app_version(),
                Some(user.user_id),
            );
        }
        tracing::info!(%org, %install, app = %app_id, "chat app updated");
        return Ok(Json(json!({ "authorizeUrl": null })));
    }
    let Some(client_reference) = row.get::<Option<String>, _>("client_reference") else {
        return Err(AppError::Invalid(format!(
            "The update added permissions, and Hamster does not have this app's client secret to ask {} again. Connect again.",
            provider.label()
        )));
    };
    // New permissions need a new token from the consent page. The app's secrets are stored
    // again under the install that consent will make; the current install keeps working until then.
    let next = Uuid::new_v4();
    let client_ref = copy_secret(install, next, client_reference).await?;
    let verification_ref = match row.get::<Option<String>, _>("verification_reference") {
        Some(reference) => match copy_secret(install, next, reference).await {
            Ok(copied) => Some(copied),
            Err(error) => {
                revoke_secrets(vec![(next, vec![client_ref])]).await;
                return Err(error);
            }
        },
        None => None,
    };
    let client_id: String = row.get("client_id");
    let saved = wait(
        &state,
        org,
        provider,
        Waiting {
            install: next,
            app_id: &app_id,
            client_id: &client_id,
            client_ref: &client_ref,
            verification_ref: verification_ref.as_deref(),
            project: row.get("project_id"),
            verified: row.get("verified"),
            initiated_by: Some(user.user_id),
        },
        &redirect,
    )
    .await;
    if saved.is_err() {
        revoke_secrets(vec![(
            next,
            std::iter::once(client_ref)
                .chain(verification_ref)
                .collect(),
        )])
        .await;
    }
    Ok(Json(json!({ "authorizeUrl": saved? })))
}

/// Records that the install has the manifest `version`, unless a consent still waits from an
/// earlier update: the provider reports new permissions only once, so the app is current only
/// after that consent. Returns whether it was recorded.
async fn mark_current(
    pool: &sqlx::PgPool,
    install: Uuid,
    org: Uuid,
    provider: &str,
    version: i64,
) -> AppResult<bool> {
    let updated = sqlx::query(
        "UPDATE chat_installs SET app_version=$2, update_notified_version=GREATEST(update_notified_version, $2), updated_at=now() WHERE id=$1 AND NOT EXISTS (SELECT 1 FROM chat_setups WHERE org_id=$3 AND provider=$4 AND expires_at>now())",
    )
    .bind(install)
    .bind(version)
    .bind(org)
    .bind(provider)
    .execute(pool)
    .await?
    .rows_affected()
        == 1;
    if updated {
        super::slack::invalidate_install_caches(install);
    }
    Ok(updated)
}

async fn copy_secret(from: Uuid, to: Uuid, reference: String) -> AppResult<String> {
    let value = secret_store::read(from, &reference).await?;
    secret_store::store(to, Uuid::new_v4(), &value).await
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_an_update_waiting_for_consent_keeps_the_old_version() -> anyhow::Result<()> {
        studio_db::test_util::isolated("chat_update", |pool| async move {
            let (org, install) = crate::chat::worker::tests::install(&pool).await?;
            sqlx::query("INSERT INTO chat_setups(install_id,org_id,provider,app_id,client_id,client_reference,app_version,state_hash,expires_at) VALUES($1,$2,'slack','A1','1.2','client-ref',2,$3,now()+interval '1 day')")
                .bind(Uuid::new_v4()).bind(org).bind("d".repeat(64)).execute(&pool).await?;
            // Slack reported the new permissions to the first update; this second one sees none.
            assert!(!super::mark_current(&pool, install, org, "slack", 2).await?);
            let version: i64 = sqlx::query_scalar("SELECT app_version FROM chat_installs WHERE id=$1").bind(install).fetch_one(&pool).await?;
            assert_eq!(version, 1);
            sqlx::query("DELETE FROM chat_setups").execute(&pool).await?;
            assert!(super::mark_current(&pool, install, org, "slack", 2).await?);
            let notified: i64 = sqlx::query_scalar(
                "SELECT update_notified_version FROM chat_installs WHERE id=$1",
            )
            .bind(install)
            .fetch_one(&pool)
            .await?;
            assert_eq!(notified, 2);
            Ok(())
        })
        .await
    }
}
