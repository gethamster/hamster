use super::*;
use axum::{body::Body, http::Request};
use http_body_util::BodyExt;
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

async fn fixture() -> (crate::test_fixture::Fixture, String) {
    let fixture = crate::test_fixture::fixture().await;
    let token = local_provisioner_tests::google_token(&fixture).await;
    let binding = fixture
        .app
        .store
        .binding("tenant-a")
        .expect("binding")
        .expect("owned binding");
    let mut client = admin_client(&fixture.app).await.expect("operator channel");
    client
        .create_workspace(CreateWorkspaceRequest {
            name: binding.workspace_id.clone(),
            labels: [
                ("platform.managed-by".into(), "sandbox-access".into()),
                ("platform.tenant-id".into(), binding.tenant_id.clone()),
            ]
            .into(),
            request_id: String::new(),
        })
        .await
        .expect("owned workspace");
    crate::templates::ensure_configured(&mut client, &binding, &fixture.app.config)
        .await
        .expect("owned templates");
    fixture
        .state
        .sandboxes
        .lock()
        .await
        .insert("tenant-a".into(), vec![sandbox()]);
    (fixture, token)
}

fn sandbox() -> Sandbox {
    Sandbox {
        metadata: Some(crate::proto::openshell::datamodel::v1::ObjectMeta {
            id: "original-sandbox-id".into(),
            name: "workspace-job".into(),
            workspace: "tenant-a".into(),
            ..Default::default()
        }),
        status: Some(SandboxStatus {
            phase: SandboxPhase::Ready as i32,
            ..Default::default()
        }),
        ..Default::default()
    }
}

async fn cascade(app: App, token: &str) -> axum::response::Response {
    crate::router(app)
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri("/v1/tenants/tenant-a/workspace?cascade=true")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .expect("cascade request"),
        )
        .await
        .expect("cascade response")
}

fn delete_calls(fixture: &crate::test_fixture::Fixture) -> usize {
    fixture
        .state
        .admin_calls
        .lock()
        .expect("admin calls")
        .iter()
        .filter(|method| method.as_str() == "DeleteSandbox")
        .count()
}

#[tokio::test]
async fn cascade_delete_reconciles_accepted_timeout() {
    let (fixture, token) = fixture().await;
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    *fixture.state.header_hold.lock().expect("header hold") =
        Some(crate::test_fixture::HeaderHold {
            method: "DeleteSandbox",
            entered: entered.clone(),
            release: release.clone(),
        });
    let app = fixture.app.clone();
    let first_token = token.clone();
    let first = tokio::spawn(async move { cascade(app, &first_token).await });
    entered.notified().await;
    // The CR watcher can remove the catalog row before the driver's Pod wait ends.
    fixture
        .state
        .sandboxes
        .lock()
        .await
        .get_mut("tenant-a")
        .expect("sandbox list")
        .clear();
    let first = first.await.expect("first cascade");
    let status = first.status();
    let body: serde_json::Value = serde_json::from_slice(
        &first
            .into_body()
            .collect()
            .await
            .expect("error body")
            .to_bytes(),
    )
    .expect("error JSON");
    assert!(
        fixture
            .app
            .store
            .binding("tenant-a")
            .expect("binding")
            .is_some()
    );
    assert!(!fixture.state.templates.lock().await.is_empty());
    assert!(
        fixture
            .state
            .workspaces
            .lock()
            .await
            .contains_key("docker/tenant-a")
    );
    let second = cascade(fixture.app.clone(), &token).await;
    assert_eq!(second.status(), StatusCode::NO_CONTENT);
    assert_eq!(delete_calls(&fixture), 1);
    release.notify_waiters();
    eprintln!(
        "cascade timeout proof: first={status} code={} binding/templates/workspace retained; second=204; DeleteSandbox=1; reply held through retry",
        body["error"]["code"]
    );
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "accepted cleanup must be pending, not a gateway failure"
    );
    assert_eq!(body["error"]["code"], "workspace_cleanup_pending");
}

#[tokio::test]
async fn cascade_delete_errors_require_exact_target_cleanup_proof() {
    for (case, error_code) in [
        ("refused", 9),
        ("driver_failed", 13),
        ("failed_reread", 9),
        ("foreign_workspace", 13),
        ("replacement", 13),
        ("renamed", 13),
        ("missing_identity", 13),
        ("empty_captured_id", 13),
        ("missing_metadata", 13),
        ("missing_status", 13),
        ("duplicate_target", 13),
        ("retained_later_page", 13),
        ("repeated_page", 13),
        ("failed_later_page", 13),
        ("absent", 13),
        ("deleting", 13),
        ("deleting_later_page", 13),
        ("absent_later_page", 13),
    ] {
        let (fixture, token) = fixture().await;
        if case == "empty_captured_id" {
            fixture
                .state
                .sandboxes
                .lock()
                .await
                .get_mut("tenant-a")
                .expect("rows")[0]
                .metadata
                .as_mut()
                .expect("metadata")
                .id
                .clear();
        }
        fixture
            .state
            .provider_refusals
            .lock()
            .expect("RPC status")
            .insert("DeleteSandbox".into(), error_code);
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        *fixture.state.header_hold.lock().expect("header hold") =
            Some(crate::test_fixture::HeaderHold {
                method: "DeleteSandbox",
                entered: entered.clone(),
                release: release.clone(),
            });
        let app = fixture.app.clone();
        let first_token = token.clone();
        let first = tokio::spawn(async move { cascade(app, &first_token).await });
        entered.notified().await;
        let mut observed = sandbox();
        match case {
            "foreign_workspace" => {
                observed.metadata.as_mut().expect("metadata").workspace = "other".into()
            }
            "replacement" => {
                observed.metadata.as_mut().expect("metadata").id = "replacement-id".into()
            }
            "renamed" => observed.metadata.as_mut().expect("metadata").name = "renamed-job".into(),
            "missing_identity" => observed.metadata.as_mut().expect("metadata").id.clear(),
            "missing_metadata" => observed.metadata = None,
            "missing_status" => observed.status = None,
            "empty_captured_id" => {
                observed.metadata.as_mut().expect("metadata").id.clear();
                observed.status.as_mut().expect("status").phase = SandboxPhase::Deleting as i32;
            }
            "deleting" | "deleting_later_page" | "duplicate_target" => {
                observed.status.as_mut().expect("status").phase = SandboxPhase::Deleting as i32
            }
            "failed_reread" => {
                fixture
                    .state
                    .provider_refusals
                    .lock()
                    .expect("RPC status")
                    .insert("ListSandboxes".into(), 14);
            }
            _ => {}
        }
        let rows = match case {
            "absent" | "absent_later_page" => vec![],
            "duplicate_target" => vec![observed.clone(), observed.clone()],
            _ => vec![observed.clone()],
        };
        fixture
            .state
            .sandboxes
            .lock()
            .await
            .insert("tenant-a".into(), rows);
        if matches!(
            case,
            "retained_later_page"
                | "deleting_later_page"
                | "repeated_page"
                | "absent_later_page"
                | "failed_later_page"
        ) {
            let mut pages = fixture.state.sandbox_pages.lock().await;
            pages.insert(
                String::new(),
                ListSandboxesResponse {
                    next_page_token: "tail".into(),
                    ..Default::default()
                },
            );
            pages.insert(
                "tail".into(),
                ListSandboxesResponse {
                    sandboxes: if matches!(case, "retained_later_page" | "deleting_later_page") {
                        vec![observed]
                    } else {
                        vec![]
                    },
                    next_page_token: if case == "repeated_page" {
                        "tail".into()
                    } else {
                        String::new()
                    },
                },
            );
        }
        let proof_hold = (case == "failed_later_page").then(|| {
            let hold = crate::test_fixture::HeaderHold {
                method: "ListSandboxes",
                entered: Arc::new(tokio::sync::Notify::new()),
                release: Arc::new(tokio::sync::Notify::new()),
            };
            *fixture.state.header_hold.lock().expect("header hold") = Some(hold.clone());
            hold
        });
        release.notify_waiters();
        if let Some(hold) = proof_hold {
            // The first proof page succeeds; only the second page read fails.
            hold.entered.notified().await;
            hold.release.notify_waiters();
            hold.entered.notified().await;
            fixture
                .state
                .provider_refusals
                .lock()
                .expect("RPC status")
                .insert("ListSandboxes".into(), 13);
            hold.release.notify_waiters();
        }
        let first = first.await.expect("cascade");
        let pending = matches!(
            case,
            "absent" | "deleting" | "deleting_later_page" | "absent_later_page"
        );
        assert_eq!(
            first.status(),
            if pending || error_code == 9 {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_GATEWAY
            },
            "{case}"
        );
        let body: serde_json::Value =
            serde_json::from_slice(&first.into_body().collect().await.expect("body").to_bytes())
                .expect("JSON");
        assert_eq!(
            body["error"]["code"],
            if pending {
                "workspace_cleanup_pending"
            } else if error_code == 9 {
                "workspace_conflict"
            } else {
                "gateway_operation_failed"
            },
            "{case}"
        );
        if case == "empty_captured_id" {
            assert_eq!(
                fixture
                    .state
                    .admin_calls
                    .lock()
                    .expect("calls")
                    .iter()
                    .filter(|method| method.as_str() == "ListSandboxes")
                    .count(),
                1,
                "an empty captured ID cannot authorize a proof read"
            );
        }
        assert!(
            fixture
                .app
                .store
                .binding("tenant-a")
                .expect("binding")
                .is_some(),
            "{case}"
        );
        assert!(!fixture.state.templates.lock().await.is_empty(), "{case}");
        assert_eq!(delete_calls(&fixture), 1, "{case}");
        if pending {
            fixture.state.sandbox_pages.lock().await.clear();
            fixture
                .state
                .sandboxes
                .lock()
                .await
                .get_mut("tenant-a")
                .expect("rows")
                .clear();
            assert_eq!(
                cascade(fixture.app.clone(), &token).await.status(),
                StatusCode::NO_CONTENT,
                "{case}"
            );
            assert_eq!(delete_calls(&fixture), 1, "{case}");
        }
    }
}

#[tokio::test]
async fn a_later_delete_failure_needs_proof_for_its_own_sandbox() {
    for (target_phase, pending) in [(SandboxPhase::Deleting, true), (SandboxPhase::Ready, false)] {
        let (fixture, token) = fixture().await;
        let mut sibling = sandbox();
        let metadata = sibling.metadata.as_mut().expect("metadata");
        metadata.id = "sibling-id".into();
        metadata.name = "workspace-sibling".into();
        fixture
            .state
            .sandboxes
            .lock()
            .await
            .insert("tenant-a".into(), vec![sibling.clone(), sandbox()]);
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        *fixture.state.header_hold.lock().expect("header hold") =
            Some(crate::test_fixture::HeaderHold {
                method: "DeleteSandbox",
                entered: entered.clone(),
                release: release.clone(),
            });
        let app = fixture.app.clone();
        let first = tokio::spawn(async move { cascade(app, &token).await });
        // The sibling's delete is accepted; only the target's later delete fails.
        entered.notified().await;
        release.notify_waiters();
        entered.notified().await;
        fixture
            .state
            .provider_refusals
            .lock()
            .expect("RPC status")
            .insert("DeleteSandbox".into(), 13);
        // The accepted sibling is still listed, in Deleting, during the proof read.
        sibling.status.as_mut().expect("status").phase = SandboxPhase::Deleting as i32;
        let mut target = sandbox();
        target.status.as_mut().expect("status").phase = target_phase as i32;
        fixture
            .state
            .sandboxes
            .lock()
            .await
            .insert("tenant-a".into(), vec![sibling, target]);
        release.notify_waiters();
        let first = first.await.expect("cascade");
        assert_eq!(
            first.status(),
            if pending {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_GATEWAY
            },
            "{target_phase:?}"
        );
        let body: serde_json::Value =
            serde_json::from_slice(&first.into_body().collect().await.expect("body").to_bytes())
                .expect("JSON");
        assert_eq!(
            body["error"]["code"],
            if pending {
                "workspace_cleanup_pending"
            } else {
                "gateway_operation_failed"
            },
            "{target_phase:?}"
        );
        assert_eq!(delete_calls(&fixture), 2, "{target_phase:?}");
    }
}

#[tokio::test]
async fn successful_delete_acknowledgement_still_requires_catalog_absence() {
    let (fixture, token) = fixture().await;
    fixture
        .state
        .retain_sandbox_on_delete
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let first = cascade(fixture.app.clone(), &token).await;
    assert_eq!(first.status(), StatusCode::CONFLICT);
    let body: serde_json::Value =
        serde_json::from_slice(&first.into_body().collect().await.expect("body").to_bytes())
            .expect("JSON");
    assert_eq!(body["error"]["code"], "workspace_cleanup_pending");
    assert_eq!(fixture.state.sandboxes.lock().await["tenant-a"].len(), 1);
    assert_eq!(
        fixture
            .state
            .admin_calls
            .lock()
            .expect("calls")
            .iter()
            .filter(|method| method.as_str() == "ListSandboxes")
            .count(),
        1,
        "successful acknowledgements do not take the error re-read path"
    );
    fixture
        .state
        .sandboxes
        .lock()
        .await
        .get_mut("tenant-a")
        .expect("rows")
        .clear();
    assert_eq!(
        cascade(fixture.app.clone(), &token).await.status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(delete_calls(&fixture), 1);
}

#[tokio::test]
async fn a_failed_initial_catalog_read_is_not_cleanup_pending() {
    let (fixture, token) = fixture().await;
    fixture
        .state
        .provider_refusals
        .lock()
        .expect("RPC status")
        .insert("ListSandboxes".into(), 13);
    let first = cascade(fixture.app.clone(), &token).await;
    assert_eq!(first.status(), StatusCode::BAD_GATEWAY);
    let body: serde_json::Value =
        serde_json::from_slice(&first.into_body().collect().await.expect("body").to_bytes())
            .expect("JSON");
    assert_eq!(body["error"]["code"], "gateway_operation_failed");
    assert_eq!(delete_calls(&fixture), 0);
    assert!(
        fixture
            .app
            .store
            .binding("tenant-a")
            .expect("binding")
            .is_some()
    );
}

#[tokio::test]
async fn slow_reconciliation_uses_the_remaining_request_budget() {
    let (fixture, token) = fixture().await;
    *fixture.state.sandbox_list_delay.lock().expect("list delay") = Some(Duration::from_secs(2));
    fixture
        .state
        .provider_refusals
        .lock()
        .expect("delete refusal")
        .insert("DeleteSandbox".into(), 9);
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    *fixture.state.header_hold.lock().expect("header hold") =
        Some(crate::test_fixture::HeaderHold {
            method: "DeleteSandbox",
            entered: entered.clone(),
            release: release.clone(),
        });
    let app = fixture.app.clone();
    let started = tokio::time::Instant::now();
    let first = tokio::spawn(async move { cascade(app, &token).await });
    entered.notified().await;
    // The first catalog read spent2s. Each proof page now approaches the10s RPC bound.
    *fixture.state.sandbox_list_delay.lock().expect("list delay") = Some(Duration::from_secs(9));
    {
        let mut pages = fixture.state.sandbox_pages.lock().await;
        pages.insert(
            String::new(),
            ListSandboxesResponse {
                next_page_token: "second".into(),
                ..Default::default()
            },
        );
        pages.insert(
            "second".into(),
            ListSandboxesResponse {
                next_page_token: "third".into(),
                ..Default::default()
            },
        );
        // The unread third page holds the exact target in Deleting: proof the deadline never reaches.
        let mut deleting = sandbox();
        deleting.status.as_mut().expect("status").phase = SandboxPhase::Deleting as i32;
        pages.insert(
            "third".into(),
            ListSandboxesResponse {
                sandboxes: vec![deleting],
                ..Default::default()
            },
        );
    }
    // Return a real conflict just before the delete RPC's bound, not a timeout.
    tokio::time::sleep(Duration::from_secs(9)).await;
    release.notify_waiters();
    let cutoff = CASCADE_RESPONSE_BUDGET - CASCADE_RESPONSE_HEADROOM;
    let first = tokio::time::timeout_at(started + cutoff + Duration::from_secs(1), first)
        .await
        .expect("cascade answers within its response budget")
        .expect("cascade task");
    let elapsed = started.elapsed();
    assert!(elapsed >= cutoff - Duration::from_secs(1));
    assert!(elapsed < cutoff + Duration::from_secs(1));
    assert_eq!(first.status(), StatusCode::CONFLICT);
    let body: serde_json::Value =
        serde_json::from_slice(&first.into_body().collect().await.expect("body").to_bytes())
            .expect("JSON");
    assert_eq!(
        body["error"]["code"], "workspace_conflict",
        "deadline preserves the original delete error, not pending or a generic timeout"
    );
    assert_eq!(
        fixture
            .state
            .admin_calls
            .lock()
            .expect("calls")
            .iter()
            .filter(|method| method.as_str() == "ListSandboxes")
            .count(),
        3,
        "initial list and two proof pages; the deadline cancels the second proof read"
    );
    assert_eq!(delete_calls(&fixture), 1);
    assert!(
        fixture
            .app
            .store
            .binding("tenant-a")
            .expect("binding")
            .is_some()
    );
    assert!(!fixture.state.templates.lock().await.is_empty());
    let _guard = tokio::time::timeout(Duration::from_secs(1), fixture.app.store.mutation.lock())
        .await
        .expect("deadline releases the unchanged mutex guard");
}

#[tokio::test]
async fn reconciliation_is_skipped_when_earlier_work_spent_the_budget() {
    let (fixture, _) = fixture().await;
    fixture
        .state
        .provider_refusals
        .lock()
        .expect("delete refusal")
        .insert("DeleteSandbox".into(), 9);
    fixture
        .state
        .sandboxes
        .lock()
        .await
        .get_mut("tenant-a")
        .expect("rows")[0]
        .status
        .as_mut()
        .expect("status")
        .phase = SandboxPhase::Deleting as i32;
    let request_started = tokio::time::Instant::now()
        - (CASCADE_RESPONSE_BUDGET - CASCADE_RESPONSE_HEADROOM - Duration::from_secs(1));
    let binding = fixture
        .app
        .store
        .binding("tenant-a")
        .expect("binding")
        .expect("owned binding");
    let error = remove_runtime(&fixture.app, &binding, true, request_started)
        .await
        .expect_err("no useful reconciliation budget remains");
    assert_eq!(
        (error.0, error.1),
        (StatusCode::CONFLICT, "workspace_conflict")
    );
    assert_eq!(
        fixture
            .state
            .admin_calls
            .lock()
            .expect("calls")
            .iter()
            .filter(|method| method.as_str() == "ListSandboxes")
            .count(),
        1,
        "skip the proof instead of extending an almost-expired request"
    );
    assert_eq!(delete_calls(&fixture), 1);
}
