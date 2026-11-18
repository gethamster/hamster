//! Installation-pinned thread images used for dependency preparation.
use crate::{ApiError, App};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use serde_json::{Value, json};

pub async fn targets(State(app): State<App>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    let principal = app
        .identity
        .authenticate(&app.store, &headers, "preparation_targets")
        .await?;
    let (binding, caller) = app
        .store
        .caller(&principal)
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "identity_unavailable"))?
        .ok_or(ApiError(StatusCode::UNAUTHORIZED, "invalid_identity"))?;
    if caller != crate::store::Caller::Owner {
        return Err(ApiError(StatusCode::FORBIDDEN, "owner_required"));
    }
    let app = app.for_tenant(&binding.tenant_id)?;
    let mut runtimes = Vec::new();
    for runtime in app.config.runtimes() {
        let config = app
            .config
            .for_runtime(runtime)
            .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "runtime_unavailable"))?;
        if let Some(thread) = config.thread_image() {
            runtimes.push(json!({"runtime": runtime, "threadImage": thread}));
        }
    }
    Ok(Json(
        json!({"tenantId": binding.tenant_id, "runtimes": runtimes}),
    ))
}
