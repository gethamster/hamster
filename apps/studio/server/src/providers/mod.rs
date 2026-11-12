//! One scoped provider registry; secrets and token refresh belong to OpenShell.
mod credentials;
mod migration;
mod mutations;
mod oauth;
mod oauth_cursor;
mod oauth_native;
mod oauth_sandbox;
mod repository;
mod routes;
#[cfg(test)]
mod tests;
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
pub(crate) use oauth::codex_models;
pub(crate) use oauth::{
    rollout_hold_seconds, start_for_member, status_for_member, submit_for_member,
};
pub(crate) use oauth_sandbox::LIVE_SECONDS as SIGN_IN_LIVE_SECONDS;
pub use oauth_sandbox::run as sweep_sign_in_sandboxes;
pub(crate) use repository::can_detach;
pub(crate) use repository::{
    authorize_credential, coding_subscriptions, selected, selected_codex_account,
};
pub use routes::router;
use serde_json::{Value, json};
use sqlx::{Row, postgres::PgRow};
use uuid::Uuid;

/// Import an operator-selected Codex sign-in into the local team fixture.
/// This is not an HTTP endpoint; normal installations retain browser sign-in.
pub async fn import_local_codex(
    state: &AppState,
    actor: Uuid,
    path: &std::path::Path,
    operation: Uuid,
) -> AppResult<()> {
    if state.config.installation != "team-alignment" || !state.config.bind.ip().is_loopback() {
        return Err(AppError::Forbidden);
    }
    let active: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM provider_connections WHERE id=$1 AND owner_user_id=$2 AND library_id='codex' AND state='active')")
        .bind(operation).bind(actor).fetch_one(&state.pool).await?;
    if active {
        return Ok(());
    }
    let auth = std::fs::read_to_string(path)
        .map_err(|_| invalid("Could not read the selected local Codex sign-in file."))?;
    mutations::create_connection(
        state,
        &CurrentUser {
            user_id: actor,
            session_id: Uuid::nil(),
        },
        mutations::Create {
            operation_id: operation,
            library_id: "codex".into(),
            method: "subscription".into(),
            scope: "personal".into(),
            name: "Local development Codex".into(),
            values: [("authJson".into(), auth)].into(),
        },
    )
    .await?;
    Ok(())
}

fn tenant() -> AppResult<String> {
    studio_core::env::var("STUDIO_SANDBOX_ACCESS_TENANT").map_err(|_| {
        AppError::Unavailable("Providers are unavailable for this installation.".into())
    })
}
fn execution_scope() -> AppResult<system_provider_library::ExecutionScope> {
    crate::sandbox_access::provider_execution_scope().map_err(AppError::Internal)
}
async fn instance_admin(state: &AppState, user: &CurrentUser) -> AppResult<bool> {
    let Some(config) = crate::auth::identity::IdentityConfig::from_env()? else {
        return Ok(false);
    };
    crate::auth::identity::installation_admin(&state.pool, user, &config.issuer).await
}
async fn current_instance_admin(pool: &sqlx::PgPool, actor: Uuid) -> AppResult<bool> {
    let Some(config) = crate::auth::identity::IdentityConfig::from_env()? else {
        return Ok(false);
    };
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM identity_administrators a JOIN external_identities e ON e.id=a.identity_id JOIN users u ON u.id=e.user_id WHERE e.user_id=$1 AND e.issuer=$2 AND u.active)")
        .bind(actor).bind(config.issuer).fetch_one(pool).await?)
}
async fn context_org(pool: &sqlx::PgPool, actor: Uuid) -> AppResult<Uuid> {
    sqlx::query_scalar(
        "SELECT org_id FROM memberships WHERE user_id=$1 AND active ORDER BY org_id LIMIT 1",
    )
    .bind(actor)
    .fetch_optional(pool)
    .await?
    .ok_or(AppError::Forbidden)
}
fn invalid(message: impl Into<String>) -> AppError {
    AppError::Invalid(message.into())
}

pub(crate) async fn import_legacy(pool: &sqlx::PgPool, actor: Uuid) -> AppResult<()> {
    let tenant = tenant()?;
    for (kind, library, profile, column, state, selected) in [
        (
            "claude",
            "claude-code",
            "claude-subscription",
            "claude_saved_at",
            "active",
            true,
        ),
        ("codex", "codex", "", "codex_saved_at", "pending", false),
    ] {
        let provider = if kind == "claude" {
            crate::coding_subscriptions::claude_provider(actor)
        } else {
            format!("legacy-codex-{}", actor.simple())
        };
        let query = format!(
            "INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,owner_user_id,created_by,label,provider_name,profile_name,state,selected,legacy_kind,created_at) SELECT md5($1 || ':' || $2 || ':' || $3::text)::uuid,$1,$4,'subscription',$4,'personal',$3,$3,$5,$6,$7,$8,$9,$2,{column} FROM member_coding_subscriptions WHERE user_id=$3 AND {column} IS NOT NULL ON CONFLICT DO NOTHING"
        );
        sqlx::query(&query)
            .bind(&tenant)
            .bind(kind)
            .bind(actor)
            .bind(library)
            .bind(if kind == "claude" { "Claude" } else { "Codex" })
            .bind(provider)
            .bind(profile)
            .bind(state)
            .bind(selected)
            .execute(pool)
            .await?;
    }
    Ok(())
}
