//! The enrolled owner's current workload pins.
//!
//! Access alone writes owner templates, and it already converges one to the
//! configured image whenever the owner places a sandbox from it. A release that
//! changes only owner images therefore changes no principal, and needs no
//! provisioner: the enrolled owner converges every configured owner placement
//! here and reads back the exact `(image, template, version)` pins enrollment
//! reports, so the runtime can give its preview exact pins again.
use crate::{ApiError, App, store::Caller, templates::OwnerWorkload};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::json;

/// `POST /v1/owner/workloads`: converges each runtime's configured owner
/// placements and returns `{"tenant_id", "owner_workloads"}` in enrollment's shape.
pub async fn refresh(State(app): State<App>, headers: HeaderMap) -> Result<Response, ApiError> {
    let principal = app.identity.authenticate(&app.store, &headers).await?;
    let (binding, caller) = app
        .store
        .caller(&principal)
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "identity_unavailable"))?
        .ok_or(ApiError(StatusCode::UNAUTHORIZED, "invalid_identity"))?;
    if caller != Caller::Owner {
        return Err(ApiError(StatusCode::FORBIDDEN, "owner_required"));
    }
    let _permit = app
        .limits
        .admit(&binding.tenant_id, crate::limits::LIFECYCLE_LIMIT)
        .await?;
    // Serialized with enrollment and placement, as every template write is.
    let _guard = app.store.mutation.lock().await;
    let mut owners: Vec<OwnerWorkload> = Vec::new();
    for runtime in app.config.runtimes() {
        let runtime_app = app.for_runtime(runtime)?;
        let config = &runtime_app.config;
        let mut client = crate::provision::admin_client(&runtime_app).await?;
        for placement in config.placements().filter(|placement| {
            config
                .owner_placements
                .iter()
                .any(|owner| owner.template == placement.template)
        }) {
            let version =
                crate::templates::converge_configured(&mut client, &binding, config, placement)
                    .await?;
            let owner = OwnerWorkload::new(placement, version);
            if !owners.contains(&owner) {
                owners.push(owner);
            }
        }
    }
    Ok((
        [("cache-control", "no-store")],
        Json(json!({"tenant_id": binding.tenant_id, "owner_workloads": owners})),
    )
        .into_response())
}

#[cfg(test)]
#[path = "owner_workloads_tests.rs"]
mod tests;
