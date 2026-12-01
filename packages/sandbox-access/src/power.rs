//! Stop compute while retaining workspace ownership and sandbox storage.
use crate::{
    ApiError, App,
    proto::openshell::v1::*,
    provision::{admin_client, request, scope},
};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use serde_json::{Value, json};

async fn authorize(app: &App, headers: &HeaderMap, tenant: &str) -> Result<(), ApiError> {
    app.identity
        .provisioner(&app.config, &app.http, headers)
        .await?;
    app.config
        .tenant_name(tenant)
        .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "invalid_tenant"))?;
    Ok(())
}

pub(crate) async fn suspend(
    State(app): State<App>,
    Path(tenant): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    authorize(&app, &headers, &tenant).await?;
    let _guard = app.store.mutation.lock().await;
    let binding = app
        .store
        .binding(&tenant)
        .map_err(store_error)?
        .ok_or(ApiError(
            StatusCode::NOT_FOUND,
            "workspace_binding_not_found",
        ))?;
    // The persisted gate precedes external writes and survives partial stops.
    app.store
        .set_compute_suspended(&tenant, true)
        .map_err(store_error)?;
    let mut stopped = true;
    for runtime in app.config.runtimes() {
        let selected = app.for_runtime(runtime)?;
        let mut client = admin_client(&selected).await?;
        let mut page_token = String::new();
        loop {
            let list = client
                .list_sandboxes(request(
                    &selected,
                    ListSandboxesRequest {
                        workspace_scope: scope(&binding.workspace_id),
                        page_size: 100,
                        page_token,
                        label_selector: String::new(),
                    },
                )?)
                .await
                .map_err(crate::provision::remote)?
                .into_inner();
            for sandbox in list.sandboxes {
                let meta = sandbox
                    .metadata
                    .ok_or(ApiError(StatusCode::CONFLICT, "sandbox_ownership_unknown"))?;
                if meta.workspace != binding.workspace_id || meta.name.is_empty() {
                    return Err(ApiError(StatusCode::CONFLICT, "sandbox_ownership_mismatch"));
                }
                if sandbox
                    .status
                    .as_ref()
                    .is_some_and(|s| s.phase == SandboxPhase::Stopped as i32)
                {
                    continue;
                }
                let result = client
                    .stop_sandbox(request(
                        &selected,
                        StopSandboxRequest {
                            workspace_scope: scope(&binding.workspace_id),
                            name: meta.name,
                            request_id: String::new(),
                        },
                    )?)
                    .await
                    .map_err(crate::provision::remote)?
                    .into_inner();
                stopped &= result
                    .sandbox
                    .and_then(|s| s.status)
                    .is_some_and(|s| s.phase == SandboxPhase::Stopped as i32);
            }
            page_token = list.next_page_token;
            if page_token.is_empty() {
                break;
            }
        }
    }
    if !stopped {
        return Err(ApiError(StatusCode::CONFLICT, "workspace_stop_pending"));
    }
    Ok(Json(
        json!({"tenant_id":tenant,"stopped":true,"retained":true}),
    ))
}

pub(crate) async fn resume(
    State(app): State<App>,
    Path(tenant): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    authorize(&app, &headers, &tenant).await?;
    let binding = {
        let _guard = app.store.mutation.lock().await;
        app.store
            .set_compute_suspended(&tenant, false)
            .map_err(store_error)?;
        app.store.binding(&tenant).map_err(store_error)?
    };
    if let Some(binding) = binding {
        crate::hosted_vertex::resume_tenant(&app, &binding).await;
    }
    // Sandboxes remain stopped until their owner explicitly starts them.
    Ok(Json(json!({"tenant_id":tenant,"admission_enabled":true})))
}

fn store_error(_: anyhow::Error) -> ApiError {
    ApiError(StatusCode::SERVICE_UNAVAILABLE, "store_unavailable")
}

#[cfg(test)]
mod tests {
    use crate::store::Store;

    #[test]
    fn stop_gate_survives_restart_without_losing_workspace_or_identity() {
        let dir = tempfile::tempdir().expect("temporary store");
        let store = Store::open(dir.path()).expect("store");
        let binding = store.prepare("test").expect("prepare");
        store.publish(binding.clone()).expect("publish");
        store.set_compute_suspended("test", true).expect("suspend");
        let restarted = Store::open(dir.path()).expect("reopen");
        assert!(restarted.compute_suspended("test").expect("gate"));
        assert_eq!(
            restarted.binding("test").expect("binding"),
            Some(binding.clone())
        );
        restarted
            .set_compute_suspended("test", false)
            .expect("resume");
        assert!(!restarted.compute_suspended("test").expect("gate"));
        assert_eq!(restarted.binding("test").expect("binding"), Some(binding));
    }
}
