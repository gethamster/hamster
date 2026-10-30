//! Compatibility metadata for retired Studio-native password credentials.
mod config;
use crate::{
    AppState,
    error::{AppError, AppResult},
};
pub use config::LocalAuthConfig;
use serde_json::{Value, json};
use uuid::Uuid;
pub(super) fn router() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/auth/local/setup", axum::routing::post(retired))
        .route("/auth/local/login", axum::routing::post(retired))
        .route(
            "/auth/local/account",
            axum::routing::get(retired).put(retired),
        )
}
async fn retired() -> AppError {
    AppError::Conflict("Studio now uses the dedicated identity service. Ask the installation administrator to migrate or recover your account; existing data is preserved.".into())
}
pub(super) async fn options(state: &AppState) -> AppResult<Value> {
    let legacy: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM local_credentials)")
        .fetch_one(&state.pool)
        .await?;
    Ok(json!({"enabled":false,"setupRequired":false,"migrationRequired":legacy}))
}
pub(super) async fn session_active(_state: &AppState, _user: Uuid) -> AppResult<bool> {
    Ok(false)
}
