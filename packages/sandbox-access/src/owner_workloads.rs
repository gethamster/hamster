//! The enrolled owner's current workload pins.
//!
//! Access alone writes owner templates, and it already converges one to the
//! configured image whenever the owner places a sandbox from it. A release that
//! changes only owner images therefore changes no principal, and needs no
//! provisioner: the enrolled owner converges every configured owner placement
//! here and reads back the exact `(image, template, version)` pins enrollment
//! reports, so the runtime can give its preview exact pins again.
//!
//! A hosted tenant may also run its own release track's owner images: the
//! provisioner assigns them (`PUT /v1/tenants/{tenant}/workspace/owner-images`) inside the
//! operator's `owner_image_repository`, and every later placement, convergence,
//! enrollment and snapshot for that tenant resolves through them.
//!
//! Its release's standard owner policies reach Access the same way
//! (`PUT /v1/tenants/{tenant}/workspace/owner-policies`): Access then accepts
//! that tenant's placements with them as well as with the operator's.
use crate::{
    ApiError, App,
    store::{Binding, Caller, OwnerImages, OwnerPolicies},
    templates::OwnerWorkload,
};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::json;

/// `POST /v1/owner/workloads`: converges each runtime's configured owner
/// placements and returns `{"tenant_id", "owner_workloads"}` in enrollment's shape.
pub async fn refresh(State(app): State<App>, headers: HeaderMap) -> Result<Response, ApiError> {
    let principal = app
        .identity
        .authenticate(&app.store, &headers, "owner_workloads")
        .await?;
    let (binding, caller) = app
        .store
        .caller(&principal)
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "identity_unavailable"))?
        .ok_or(ApiError(StatusCode::UNAUTHORIZED, "invalid_identity"))?;
    if caller != Caller::Owner {
        return Err(ApiError(StatusCode::FORBIDDEN, "owner_required"));
    }
    let app = app.for_tenant(&binding.tenant_id)?;
    let (window, limit) = crate::limits::budget(&binding.tenant_id, "workloads", caller);
    let _permit = app
        .limits
        .admit_as(&window, limit, "owner:workloads")
        .await?;
    // Serialized with enrollment and placement, as every template write is.
    let _guard = app.store.mutation.lock().await;
    let owners = converge(&app, &binding).await?;
    Ok(response(&binding, owners))
}

/// `PUT /v1/tenants/{tenant}/workspace/owner-images`: the provisioner assigns an enrolled
/// tenant its own owner images, converges its owner templates to them and returns
/// the same `{"tenant_id", "owner_workloads"}` as the owner refresh. Existing
/// sandboxes keep their image; the next placement uses the new one.
pub async fn assign(
    State(app): State<App>,
    Path(tenant): Path<String>,
    headers: HeaderMap,
    Json(images): Json<OwnerImages>,
) -> Result<Response, ApiError> {
    let _permit = app
        .limits
        .admit("platform-provisioner", crate::limits::LIFECYCLE_LIMIT)
        .await?;
    app.identity
        .provisioner(&app.config, &app.http, &headers)
        .await?;
    app.config
        .tenant_name(&tenant)
        .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "invalid_tenant"))?;
    let config = app.config.with_owner_images(&images).map_err(|_| {
        ApiError(
            StatusCode::BAD_REQUEST,
            "owner_images_outside_operator_ceiling",
        )
    })?;
    let _guard = app.store.mutation.lock().await;
    let binding = app
        .store
        .binding(&tenant)
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "store_unavailable"))?
        .ok_or(ApiError(StatusCode::CONFLICT, "workspace_not_enrolled"))?;
    app.store
        .set_owner_images(&tenant, &images)
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "store_unavailable"))?;
    let mut tenant_app = app.clone();
    tenant_app.config = std::sync::Arc::new(config);
    let owners = converge(&tenant_app, &binding).await?;
    Ok(response(&binding, owners))
}

/// `PUT /v1/tenants/{tenant}/workspace/owner-policies`: the provisioner gives an
/// enrolled tenant its release's standard owner policies, one or two per owner
/// template. Access accepts that tenant's placements with them in addition to the
/// operator's, and returns `{"tenant_id", "owner_policies"}`. Each call replaces
/// the tenant's previous set; templates hold no policy, so nothing converges.
pub async fn assign_policies(
    State(app): State<App>,
    Path(tenant): Path<String>,
    headers: HeaderMap,
    Json(policies): Json<OwnerPolicies>,
) -> Result<Response, ApiError> {
    let _permit = app
        .limits
        .admit("platform-provisioner", crate::limits::LIFECYCLE_LIMIT)
        .await?;
    app.identity
        .provisioner(&app.config, &app.http, &headers)
        .await?;
    app.config
        .tenant_name(&tenant)
        .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "invalid_tenant"))?;
    app.config.with_owner_policies(&policies).map_err(|error| {
        if error
            .downcast_ref::<crate::config::UnreadableOwnerPolicy>()
            .is_some()
        {
            ApiError(StatusCode::BAD_REQUEST, "owner_policy_unreadable")
        } else {
            ApiError(
                StatusCode::BAD_REQUEST,
                "owner_policies_outside_operator_templates",
            )
        }
    })?;
    let _guard = app.store.mutation.lock().await;
    let binding = app
        .store
        .binding(&tenant)
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "store_unavailable"))?
        .ok_or(ApiError(StatusCode::CONFLICT, "workspace_not_enrolled"))?;
    app.store
        .set_owner_policies(&tenant, &policies)
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "store_unavailable"))?;
    Ok((
        [("cache-control", "no-store")],
        Json(json!({"tenant_id": binding.tenant_id, "owner_policies": policies})),
    )
        .into_response())
}

/// Converge each runtime's owner placements for one tenant; the caller holds the
/// store mutation lock.
async fn converge(app: &App, binding: &Binding) -> Result<Vec<OwnerWorkload>, ApiError> {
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
                crate::templates::converge_configured(&mut client, binding, config, placement)
                    .await?;
            let owner = OwnerWorkload::new(placement, version);
            if !owners.contains(&owner) {
                owners.push(owner);
            }
        }
    }
    Ok(owners)
}

fn response(binding: &Binding, owners: Vec<OwnerWorkload>) -> Response {
    (
        [("cache-control", "no-store")],
        Json(json!({"tenant_id": binding.tenant_id, "owner_workloads": owners})),
    )
        .into_response()
}

#[cfg(test)]
#[path = "owner_workloads_tests.rs"]
mod tests;
