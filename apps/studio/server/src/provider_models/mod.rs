//! Scoped model choices reuse the connected OpenShell provider registry.
pub(crate) mod budgets;
mod catalog;
pub(crate) mod credentials;
mod selection;
mod settings;
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult, ModelRefusal},
    intelligence::ExecutionContext,
};
pub(crate) use selection::{
    Selection, authorize_call, authorize_selected, hosted_coding, native, selected,
};
use serde_json::{Value, json};
pub use settings::router;
pub(crate) use settings::{Save, catalog_for, save_default, settings_for};
use sqlx::{Row, postgres::PgRow};
use uuid::Uuid;
fn tenant() -> AppResult<String> {
    studio_core::env::var("STUDIO_SANDBOX_ACCESS_TENANT").map_err(|_| {
        AppError::Unavailable("Model settings are unavailable. Try again in a few minutes.".into())
    })
}
fn invalid(message: &str) -> AppError {
    AppError::Invalid(message.into())
}
fn compatible(library: &str) -> Option<&'static str> {
    match library {
        "openrouter" => Some("openrouter"),
        "tuara" => Some("tuara"),
        "openai" => Some("openai"),
        "anthropic" => Some("anthropic"),
        "codex" => Some("chatgpt"),
        "gcp" => Some("vertex"),
        _ => None,
    }
}
fn valid_model(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= 256
        && !model.contains("//")
        && model
            .split('/')
            .all(|part| !part.is_empty() && !matches!(part, "." | ".."))
        && model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:/".contains(&b))
}
async fn instance_admin(state: &AppState, user: &CurrentUser) -> AppResult<bool> {
    let Some(config) = crate::auth::identity::IdentityConfig::from_env()? else {
        return Ok(false);
    };
    crate::auth::identity::installation_admin(&state.pool, user, &config.issuer).await
}
/// Whether `user` holds the installation administrator role, without the recent browser
/// sign-in Settings > Models checks: an agent connection has no browser session.
pub(crate) async fn installation_administrator(state: &AppState, user: Uuid) -> AppResult<bool> {
    let Some(config) = crate::auth::identity::IdentityConfig::from_env()? else {
        return Ok(false);
    };
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM identity_administrators a JOIN external_identities e ON e.id=a.identity_id WHERE e.user_id=$1 AND e.issuer=$2)")
        .bind(user)
        .bind(&config.issuer)
        .fetch_one(&state.pool)
        .await?)
}
fn visible(row: &PgRow, user: Uuid) -> bool {
    row.get::<String, _>("scope") == "instance"
        || row.get::<Option<Uuid>, _>("owner_user_id") == Some(user)
}
async fn connection(state: &AppState, user: Uuid, id: Uuid) -> AppResult<PgRow> {
    let row = sqlx::query("SELECT * FROM provider_connections WHERE id=$1 AND tenant_id=$2")
        .bind(id)
        .bind(tenant()?)
        .fetch_optional(&state.pool)
        .await?
        .ok_or(AppError::NotFound)?;
    if !visible(&row, user) {
        return Err(AppError::NotFound);
    }
    if row.get::<String, _>("state") != "active"
        || !row.get::<bool, _>("selected")
        || compatible(&row.get::<String, _>("library_id")).is_none()
    {
        return Err(invalid("Choose a connected model provider."));
    }
    Ok(row)
}

#[cfg(test)]
mod hosted_tests;
#[cfg(test)]
mod tests;
