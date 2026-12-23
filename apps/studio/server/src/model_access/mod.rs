//! Studio owns hosted connection selection, finite admission and current authorization.
pub use studio_core::model_access_config as config;
pub mod admission_pool;
pub(crate) mod coding;
mod connections;
mod permits;
pub mod platform;
pub(crate) use permits::{
    MAX_CALL_OUTPUT_BYTES, aggregate, interactive_window, reserve_output, reserve_selected_scoped,
};
#[cfg(test)]
pub(crate) use permits::{budget_usage, reserve_selected};
pub(crate) mod router_providers;
mod routes;
pub(crate) mod sessions;
#[cfg(test)]
pub(crate) mod smoke;
pub mod vertex;
use crate::{
    AppState,
    error::{AppError, AppResult, ModelRefusal},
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
/// The API a hosted model call uses. It decides what a call reserves, so every match on it
/// names each one: a new provider does not build until those decisions are made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Wire {
    OpenRouter,
    Tuara,
    OpenAiChat,
    OpenAiResponses,
    Codex,
    Anthropic,
    Vertex,
}
impl Wire {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::OpenRouter => platform::ROUTER,
            Self::Tuara => "tuara.chat",
            Self::OpenAiChat => "openai.chat",
            Self::OpenAiResponses => "openai.responses",
            Self::Codex => "codex.responses",
            Self::Anthropic => platform::PROVIDER,
            Self::Vertex => vertex::PROVIDER,
        }
    }
}
/// A refused model admission. The 403 body stays generic, so the log names the check.
pub(crate) fn denied(check: &'static str) -> AppError {
    tracing::warn!(check, "hosted model admission denied");
    AppError::Forbidden
}
/// No active default hosted model connection: an administrator's step, not a permission
/// failure. A 4xx keeps it final, and its code reaches the person as its sentence.
pub(crate) fn no_hosted_connection(provider: &str) -> AppError {
    tracing::warn!(
        provider,
        "hosted model admission denied: no active default connection"
    );
    ModelRefusal::HostedModelNotTurnedOn.into()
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
/// The wire a request names when no saved selection does; any other name is refused.
fn route(provider: &str) -> AppResult<Wire> {
    match provider {
        "openai.responses" => Ok(Wire::OpenAiResponses),
        platform::PROVIDER => Ok(Wire::Anthropic),
        vertex::PROVIDER => Ok(Wire::Vertex),
        _ => Err(AppError::Forbidden),
    }
}
pub async fn reserve(state: &AppState, args: &Value) -> AppResult<Value> {
    reserve_scoped(state, args, None).await
}
pub(crate) async fn reserve_scoped(
    state: &AppState,
    args: &Value,
    pre_scoped: Option<(&AppState, &crate::intelligence::ExecutionContext)>,
) -> AppResult<Value> {
    let state = &admission_pool::state(state);
    if let Some(config) = platform::from_env()? {
        return platform::execute_scoped(state, &config, "budget.reserve", args, pre_scoped).await;
    }
    if let Some(config) = vertex::from_env()?.filter(|config| config.brokered) {
        return vertex::execute_scoped(state, &config, "budget.reserve", args, pre_scoped).await;
    }
    let config = config::from_env()?.ok_or(AppError::Forbidden)?;
    permits::reserve_scoped(state, &config, args, pre_scoped).await
}
#[cfg(test)]
#[path = "tests.rs"]
mod tests;
