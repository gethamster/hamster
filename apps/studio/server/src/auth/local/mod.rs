//! Standalone local accounts share Studio's opaque sessions and resource policies.
mod config;
mod password;
mod routes;
pub use config::LocalAuthConfig;
pub(super) fn router() -> axum::Router<AppState> {
    routes::router()
}
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use axum::http::{HeaderMap, header};
use serde_json::{Value, json};
use uuid::Uuid;

fn guard(state: &AppState, headers: &HeaderMap, write: bool) -> AppResult<()> {
    if !state.config.local_auth.enabled()
        || state
            .config
            .local_auth
            .validate(
                &state.config.public_origin,
                state.config.bind,
                state.config.local_container,
                &state.config.federation.mode,
            )
            .is_err()
    {
        return Err(AppError::NotFound);
    }
    let url = url::Url::parse(&state.config.public_origin).map_err(|_| AppError::Forbidden)?;
    let authority = &url[url::Position::BeforeHost..url::Position::AfterPort];
    if headers.get(header::HOST).and_then(|v| v.to_str().ok()) != Some(authority)
        || (write
            && headers.get(header::ORIGIN).and_then(|v| v.to_str().ok())
                != Some(state.config.public_origin.as_str()))
    {
        return Err(AppError::Forbidden);
    }
    Ok(())
}
fn username(value: &str) -> AppResult<String> {
    let name = value.trim().to_ascii_lowercase();
    if !(3..=64).contains(&name.len())
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        || !name.as_bytes()[0].is_ascii_alphanumeric()
    {
        return Err(AppError::Invalid(
            "Use a username of 3–64 letters, numbers, dots, hyphens or underscores.".into(),
        ));
    }
    Ok(name)
}
pub(super) async fn options(state: &AppState) -> AppResult<Value> {
    if !state.config.local_auth.enabled() {
        return Ok(json!({"enabled":false,"setupRequired":false}));
    }
    let existing: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM users) OR EXISTS(SELECT 1 FROM organizations)",
    )
    .fetch_one(&state.pool)
    .await?;
    let single_account: bool = sqlx::query_scalar("SELECT count(*)=1 FROM (SELECT c.user_id FROM local_credentials c JOIN users u ON u.id=c.user_id WHERE c.active AND u.active LIMIT 2) accounts").fetch_one(&state.pool).await?;
    Ok(json!({"enabled":true,"setupRequired":!existing,"singleAccount":single_account}))
}
pub(super) async fn session_active(state: &AppState, user: Uuid) -> AppResult<bool> {
    if !state.config.local_auth.enabled() {
        return Ok(false);
    }
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM local_credentials c JOIN users u ON u.id=c.user_id WHERE c.user_id=$1 AND c.active AND u.active)")
        .bind(user).fetch_one(&state.pool).await?)
}

#[cfg(test)]
mod tests;
