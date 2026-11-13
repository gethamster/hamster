//! Studio owns hosted connection selection, finite admission and current authorization.
pub use studio_core::model_access_config as config;
mod connections;
mod permits;
pub(crate) use permits::{
    aggregate, budget_usage, interactive_window, reserve_output, reserve_selected,
};
pub(crate) mod router_providers;
mod routes;
#[cfg(test)]
pub(crate) mod smoke;
pub mod vertex;
use crate::{
    AppState,
    error::{AppError, AppResult},
};
pub use routes::router;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;
fn text<'a>(value: &'a Value, key: &str, max: usize) -> AppResult<&'a str> {
    value[key]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= max)
        .ok_or(AppError::Forbidden)
}
fn id(value: &Value, key: &str) -> AppResult<Uuid> {
    text(value, key, 64)?
        .parse()
        .map_err(|_| AppError::Forbidden)
}
fn number(value: &Value, key: &str) -> AppResult<i64> {
    value[key]
        .as_i64()
        .filter(|n| *n >= 0)
        .ok_or(AppError::Forbidden)
}
/// A refused model admission. The 403 body stays generic, so the log names the check.
pub(crate) fn denied(check: &'static str) -> AppError {
    tracing::warn!(check, "hosted model admission denied");
    AppError::Forbidden
}
/// No active default hosted model connection: an operator step, not a permission
/// failure. A 4xx keeps it final, and the agent relays the text as written.
pub(crate) fn no_hosted_connection(provider: &str) -> AppError {
    tracing::warn!(
        provider,
        "hosted model admission denied: no active default connection"
    );
    AppError::Conflict(
        "This organization has no hosted model turned on. Ask your Supabuild administrator to turn one on."
            .into(),
    )
}
fn hash(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}
fn random() -> AppResult<String> {
    use base64::Engine;
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|_| {
        AppError::Unavailable("Model access is unavailable. Try again in a few minutes.".into())
    })?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}
fn route(provider: &str) -> AppResult<()> {
    if matches!(
        provider,
        "openai.responses" | "anthropic.messages" | vertex::PROVIDER
    ) {
        Ok(())
    } else {
        Err(AppError::Forbidden)
    }
}
pub async fn reserve(state: &AppState, args: &Value) -> AppResult<Value> {
    if let Some(config) = vertex::from_env()?.filter(|config| config.brokered) {
        return vertex::execute(state, &config, "budget.reserve", args).await;
    }
    let config = config::from_env()?.ok_or(AppError::Forbidden)?;
    permits::reserve(state, &config, args).await
}
#[cfg(test)]
#[path = "tests.rs"]
mod tests;
