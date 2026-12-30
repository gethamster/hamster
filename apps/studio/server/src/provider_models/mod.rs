//! Scoped model choices reuse the connected OpenShell provider registry.
mod advertised_names;
pub(crate) mod budgets;
pub(crate) mod catalog;
pub(crate) mod coding;
mod credential_source;
pub(crate) mod credentials;
pub(crate) mod decisions;
pub(crate) mod endpoints;
pub(crate) mod fallback;
pub(crate) mod outage;
pub(crate) mod rate_limit_hint;
mod reasoning;
pub(crate) mod refused_key;
pub(crate) mod saved_openrouter;
mod selection;
mod settings;
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult, ModelRefusal},
    intelligence::ExecutionContext,
};
pub(crate) use selection::{
    ModelProvider, Selection, authorize_call, authorize_selected, hosted_coding, hosted_transport,
    native, selected,
};
use serde_json::{Value, json};
pub use settings::router;
pub fn fallback_router() -> axum::Router<AppState> {
    fallback::router()
}
pub(crate) use settings::{Save, catalog_for, chief_has_model, save_default, settings_for};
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
fn compatible(library: &str) -> Option<ModelProvider> {
    match library {
        "openrouter" => Some(ModelProvider::OpenRouter),
        "tuara" => Some(ModelProvider::Tuara),
        "openai" => Some(ModelProvider::OpenAi),
        "anthropic" => Some(ModelProvider::Anthropic),
        "codex" => Some(ModelProvider::ChatGpt),
        "gcp" => Some(ModelProvider::Vertex),
        "openai-compatible" => Some(ModelProvider::OpenAiCompatible),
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
