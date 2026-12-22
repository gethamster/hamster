//! Stop compute while retaining workspace ownership and sandbox storage.
use crate::{
    ApiError, App,
    proto::openshell::v1::*,
    provision::{admin_client, request, scope},
};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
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

#[derive(Deserialize)]
pub(crate) struct SuspendQuery {
    /// Sent for a customer's suspension. Billing enforcement omits it, as does
    /// a tenant-manager older than this field, so admission then stays closed.
    #[serde(default)]
    reopen_on_refusal: bool,
}

pub(crate) async fn suspend(
    State(app): State<App>,
    Path(tenant): Path<String>,
    Query(query): Query<SuspendQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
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
    // Serialize gate changes with provisioning. A customer's suspension refused
    // before it sent a stop leaves the workspace as it was. The gate is saved
    // before any stop, so one already closed can mean an earlier unfinished stop
    // and never reopens here. A sandbox found stopped is no such evidence: it
    // stays stopped after its owner stops it or the workspace resumes.
    let mut keep_closed =
        !query.reopen_on_refusal || app.store.compute_suspended(&tenant).map_err(store_error)?;
    app.store
        .set_compute_suspended(&tenant, true)
        .map_err(store_error)?;
    let mut pending = None;
    for runtime in app.config.runtimes() {
        match stop_runtime(&app, runtime, &binding.workspace_id, &mut keep_closed).await {
            Ok(true) => {}
            Ok(false) => {
                pending.get_or_insert(runtime);
            }
            Err(error) => {
                // A 409 can confirm refusal before a stop. A 5xx leaves the outcome uncertain.
                if !keep_closed && error.0 == StatusCode::CONFLICT {
                    app.store
                        .set_compute_suspended(&tenant, false)
                        .map_err(store_error)?;
                }
                return Ok(error.response(Some(runtime)));
            }
        }
    }
    if let Some(runtime) = pending {
        if !keep_closed {
            app.store
                .set_compute_suspended(&tenant, false)
                .map_err(store_error)?;
        }
        return Ok(ApiError(StatusCode::CONFLICT, "workspace_stop_pending").response(Some(runtime)));
    }
    Ok(Json(json!({"tenant_id":tenant,"stopped":true,"retained":true})).into_response())
}

async fn stop_runtime(
    app: &App,
    runtime: crate::runtime::Runtime,
    workspace: &str,
    keep_closed: &mut bool,
) -> Result<bool, ApiError> {
    let mut stopped = true;
    let selected = app.for_runtime(runtime)?;
    let mut client = admin_client(&selected).await?;
    let mut page_token = String::new();
    loop {
        let list = client
            .list_sandboxes(request(
                &selected,
                ListSandboxesRequest {
                    workspace_scope: scope(workspace),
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
            if meta.workspace != workspace || meta.name.is_empty() {
                return Err(ApiError(StatusCode::CONFLICT, "sandbox_ownership_mismatch"));
            }
            // Only an owned, observed transition is pending. A gateway
            // precondition alone can mean a permanent refusal.
            match sandbox.status.as_ref().map(SandboxStatus::phase) {
                Some(SandboxPhase::Stopped) => continue,
                Some(
                    SandboxPhase::Provisioning | SandboxPhase::Starting | SandboxPhase::Deleting,
                ) => {
                    stopped = false;
                    continue;
                }
                _ => {}
            }
            let stop = request(
                &selected,
                StopSandboxRequest {
                    workspace_scope: scope(workspace),
                    name: meta.name,
                    request_id: String::new(),
                },
            )?;
            // This write may take effect even if a later page or runtime refuses.
            *keep_closed = true;
            let result = client
                .stop_sandbox(stop)
                .await
                .map_err(crate::provision::remote)?
                .into_inner();
            match result.sandbox.and_then(|s| s.status).map(|s| s.phase()) {
                Some(SandboxPhase::Stopped) => {}
                Some(SandboxPhase::Stopping) => stopped = false,
                _ => return Err(ApiError(StatusCode::CONFLICT, "sandbox_stop_unconfirmed")),
            }
        }
        page_token = list.next_page_token;
        if page_token.is_empty() {
            break;
        }
    }
    Ok(stopped)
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

#[cfg(test)]
mod suspension_tests {
    use super::*;
    use crate::{store::Store, test_fixture::Fixture};
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    const CUSTOMER: &str = "suspend?reopen_on_refusal=true";

    async fn setup() -> (Fixture, String) {
        let mut f = crate::test_fixture::fixture().await;
        let config = std::sync::Arc::make_mut(&mut f.app.config);
        config.standard_runtime = Some(crate::runtime::StandardRuntime {
            gateway_endpoint: f.standard_endpoint.clone(),
            sandbox_image: config.sandbox_image.clone(),
            sandbox_resource_profile: config.sandbox_resource_profile,
            owner_placements: config.owner_placements.clone(),
            owner_policies: config.owner_policies.clone(),
        });
        let token = crate::provision::local_provisioner_tests::google_token(&f).await;
        (f, token)
    }

    fn sandbox(owner: &str, phase: SandboxPhase) -> Sandbox {
        Sandbox {
            metadata: Some(crate::proto::openshell::datamodel::v1::ObjectMeta {
                name: "job".into(),
                workspace: owner.into(),
                ..Default::default()
            }),
            status: Some(SandboxStatus {
                phase: phase as i32,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    async fn post(f: &Fixture, token: &str, action: &str, expected: StatusCode) -> Value {
        let response = crate::router(f.app.clone())
            .oneshot(
                Request::post(format!("/v1/tenants/tenant-a/workspace/{action}"))
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), expected);
        serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), 4096)
                .await
                .expect("body"),
        )
        .expect("json")
    }

    #[tokio::test]
    async fn suspension_checks_both_empty_runtimes_and_resume_reopens_admission() {
        let (f, token) = setup().await;
        let body = post(&f, &token, CUSTOMER, StatusCode::OK).await;
        assert_eq!(body["stopped"], true);
        assert_eq!(body["retained"], true);
        assert_eq!(
            f.state.admin_calls.lock().expect("calls").as_slice(),
            ["ListSandboxes", "ListSandboxes"]
        );
        assert_eq!(
            post(&f, &token, "resume", StatusCode::OK).await["admission_enabled"],
            true
        );
        assert!(!f.app.store.compute_suspended("tenant-a").expect("gate"));
    }

    #[tokio::test]
    async fn suspension_distinguishes_transitions_ownership_and_unknown_gateway_conflicts() {
        let (f, token) = setup().await;
        for (owner, phase, code) in [
            (
                "other",
                SandboxPhase::Starting,
                "sandbox_ownership_mismatch",
            ),
            ("tenant-a", SandboxPhase::Starting, "workspace_stop_pending"),
        ] {
            f.state
                .sandboxes
                .lock()
                .await
                .insert("tenant-a".into(), vec![sandbox(owner, phase)]);
            let body = post(&f, &token, CUSTOMER, StatusCode::CONFLICT).await;
            assert_eq!(body["error"]["code"], code);
            assert_eq!(body["error"]["runtime"], "docker");
            assert!(
                !f.app
                    .store
                    .compute_suspended("tenant-a")
                    .expect("admission")
            );
            assert!(
                !f.state
                    .admin_calls
                    .lock()
                    .expect("calls")
                    .iter()
                    .any(|call| call == "StopSandbox")
            );
        }
        f.state
            .sandboxes
            .lock()
            .await
            .insert("tenant-a".into(), vec![Sandbox::default()]);
        let missing = post(&f, &token, CUSTOMER, StatusCode::CONFLICT).await;
        assert_eq!(missing["error"]["code"], "sandbox_ownership_unknown");
        f.app
            .store
            .set_compute_suspended("tenant-a", true)
            .expect("existing stop");
        f.state.sandboxes.lock().await.insert(
            "tenant-a".into(),
            vec![sandbox("tenant-a", SandboxPhase::Ready)],
        );
        f.state
            .provider_refusals
            .lock()
            .expect("refusals")
            .insert("standard/ListSandboxes".into(), 9);
        let body = post(&f, &token, CUSTOMER, StatusCode::CONFLICT).await;
        assert_eq!(body["error"]["code"], "workspace_conflict");
        assert_eq!(body["error"]["runtime"], "standard");
        assert!(
            f.app
                .store
                .compute_suspended("tenant-a")
                .expect("existing gate")
        );
        f.state.provider_refusals.lock().expect("refusals").clear();
        assert_eq!(
            post(&f, &token, CUSTOMER, StatusCode::OK).await["stopped"],
            true
        );
    }

    #[tokio::test]
    async fn a_sent_stop_keeps_admission_closed_until_resume() {
        for pending in [false, true] {
            let (f, token) = setup().await;
            f.state.sandboxes.lock().await.insert(
                "docker/tenant-a".into(),
                vec![sandbox("tenant-a", SandboxPhase::Ready)],
            );
            f.state
                .stop_pending
                .store(pending, std::sync::atomic::Ordering::SeqCst);
            let body = post(
                &f,
                &token,
                CUSTOMER,
                if pending {
                    StatusCode::CONFLICT
                } else {
                    StatusCode::OK
                },
            )
            .await;
            if pending {
                assert_eq!(body["error"]["code"], "workspace_stop_pending");
                assert_eq!(body["error"]["runtime"], "docker");
            } else {
                assert_eq!(body["stopped"], true);
            }
            assert_eq!(
                f.state.admin_calls.lock().expect("calls").as_slice(),
                ["ListSandboxes", "StopSandbox", "ListSandboxes"]
            );
            assert!(f.app.store.compute_suspended("tenant-a").expect("gate"));
        }
    }

    #[tokio::test]
    async fn a_partial_stop_survives_a_conflict_on_the_next_runtime() {
        for (phase, owner, code) in [
            (SandboxPhase::Ready, "tenant-a", "workspace_stop_pending"),
            (SandboxPhase::Ready, "other", "sandbox_ownership_mismatch"),
        ] {
            let (f, token) = setup().await;
            let mut sandboxes = f.state.sandboxes.lock().await;
            sandboxes.insert("docker/tenant-a".into(), vec![sandbox("tenant-a", phase)]);
            sandboxes.insert(
                "standard/tenant-a".into(),
                vec![sandbox(owner, SandboxPhase::Starting)],
            );
            drop(sandboxes);
            let body = post(&f, &token, CUSTOMER, StatusCode::CONFLICT).await;
            assert_eq!(body["error"]["code"], code);
            assert_eq!(body["error"]["runtime"], "standard");
            assert!(f.app.store.compute_suspended("tenant-a").expect("gate"));
            assert_eq!(
                f.state.sandboxes.lock().await["docker/tenant-a"][0]
                    .status
                    .as_ref()
                    .expect("status")
                    .phase(),
                SandboxPhase::Stopped
            );
        }
    }

    #[tokio::test]
    async fn a_refusal_before_any_stop_reopens_admission_only_for_a_customer() {
        for (action, closed) in [(CUSTOMER, false), ("suspend", true)] {
            let (f, token) = setup().await;
            let mut sandboxes = f.state.sandboxes.lock().await;
            sandboxes.insert(
                "docker/tenant-a".into(),
                vec![sandbox("tenant-a", SandboxPhase::Stopped)],
            );
            sandboxes.insert(
                "standard/tenant-a".into(),
                vec![sandbox("other", SandboxPhase::Ready)],
            );
            drop(sandboxes);
            let body = post(&f, &token, action, StatusCode::CONFLICT).await;
            assert_eq!(body["error"]["code"], "sandbox_ownership_mismatch");
            assert_eq!(
                f.state.admin_calls.lock().expect("calls").as_slice(),
                ["ListSandboxes", "ListSandboxes"]
            );
            assert_eq!(
                f.app.store.compute_suspended("tenant-a").expect("gate"),
                closed
            );
        }
    }

    #[tokio::test]
    async fn an_unfinished_stop_keeps_admission_closed_after_a_restart() {
        let (mut f, token) = setup().await;
        f.state.sandboxes.lock().await.insert(
            "docker/tenant-a".into(),
            vec![sandbox("tenant-a", SandboxPhase::Ready)],
        );
        f.state
            .stop_pending
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let body = post(&f, &token, CUSTOMER, StatusCode::CONFLICT).await;
        assert_eq!(body["error"]["code"], "workspace_stop_pending");

        f.app.store = Store::open(&f.app.config.state_dir).expect("restart");
        // The restarted process sends no stop of its own before the refusal.
        f.state.sandboxes.lock().await.insert(
            "docker/tenant-a".into(),
            vec![sandbox("other", SandboxPhase::Stopped)],
        );
        f.state.admin_calls.lock().expect("calls").clear();
        let body = post(&f, &token, CUSTOMER, StatusCode::CONFLICT).await;
        assert_eq!(body["error"]["code"], "sandbox_ownership_mismatch");
        assert_eq!(
            f.state.admin_calls.lock().expect("calls").as_slice(),
            ["ListSandboxes"]
        );
        assert!(f.app.store.compute_suspended("tenant-a").expect("gate"));
    }

    #[tokio::test]
    async fn a_gateway_conflict_after_dispatch_cannot_reopen_admission() {
        let (f, token) = setup().await;
        f.state.sandboxes.lock().await.insert(
            "docker/tenant-a".into(),
            vec![sandbox("tenant-a", SandboxPhase::Ready)],
        );
        f.state
            .provider_refusals
            .lock()
            .expect("refusals")
            .insert("docker/StopSandbox".into(), 9);
        let body = post(&f, &token, CUSTOMER, StatusCode::CONFLICT).await;
        assert_eq!(body["error"]["code"], "workspace_conflict");
        assert!(f.app.store.compute_suspended("tenant-a").expect("gate"));
    }

    #[tokio::test]
    async fn only_a_definite_refusal_before_a_stop_reopens_admission() {
        for (grpc, status, closed) in [
            (9, StatusCode::CONFLICT, false),
            (14, StatusCode::BAD_GATEWAY, true),
        ] {
            let (f, token) = setup().await;
            f.state
                .provider_refusals
                .lock()
                .expect("refusals")
                .insert("docker/ListSandboxes".into(), grpc);
            let body = post(&f, &token, CUSTOMER, status).await;
            assert_eq!(body["error"]["runtime"], "docker");
            assert_eq!(
                f.app.store.compute_suspended("tenant-a").expect("gate"),
                closed
            );
        }
    }
}
