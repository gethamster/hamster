use super::*;
use crate::proto::openshell::datamodel::v1::{ObjectMeta, Provider, Workspace};
use std::sync::Arc;

async fn seed(f: &crate::test_fixture::Fixture, runtime: &str) -> Binding {
    let binding = f.app.store.prepare("tenant-c").expect("binding");
    f.state.workspaces.lock().await.insert(
        format!("{runtime}/tenant-c"),
        Workspace {
            metadata: Some(ObjectMeta {
                name: "tenant-c".into(),
                labels: [
                    ("platform.managed-by".into(), "sandbox-access".into()),
                    ("platform.tenant-id".into(), "tenant-c".into()),
                ]
                .into(),
                deletion_time: Some(Default::default()),
                ..Default::default()
            }),
            ..Default::default()
        },
    );
    for name in ["github-user", "github-repo", "system-provider"] {
        let key = format!("{runtime}/tenant-c/{name}");
        f.state.providers.lock().await.insert(
            key.clone(),
            Provider {
                metadata: Some(ObjectMeta {
                    name: name.into(),
                    workspace: "tenant-c".into(),
                    ..Default::default()
                }),
                r#type: name.into(),
                ..Default::default()
            },
        );
        f.state.profiles.lock().await.insert(
            key,
            ProviderProfile {
                id: name.into(),
                scope: "workspace".into(),
                source: "user".into(),
                ..Default::default()
            },
        );
    }
    f.state.profiles.lock().await.insert(
        format!("{runtime}/tenant-c/builtin"),
        ProviderProfile {
            id: "builtin".into(),
            scope: "platform".into(),
            source: "builtin".into(),
            ..Default::default()
        },
    );
    f.state.providers.lock().await.insert(
        format!("{runtime}/tenant-other/peer"),
        Provider {
            metadata: Some(ObjectMeta {
                name: "peer".into(),
                workspace: "tenant-other".into(),
                ..Default::default()
            }),
            ..Default::default()
        },
    );
    binding
}

#[tokio::test]
async fn cascade_deletes_paginated_providers_and_profiles_on_both_runtimes() {
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;
    let mut f = crate::test_fixture::fixture().await;
    let binding = seed(&f, "docker").await;
    seed(&f, "standard").await;
    f.app.store.publish(binding).expect("publish");
    let mut config = f.app.config.as_ref().clone();
    config.standard_runtime = Some(crate::runtime::StandardRuntime {
        gateway_endpoint: f.standard_endpoint.clone(),
        sandbox_image: config.sandbox_image.clone(),
        sandbox_resource_profile: config.sandbox_resource_profile,
        owner_placements: config.owner_placements.clone(),
        owner_policies: config.owner_policies.clone(),
    });
    f.app.config = Arc::new(config);
    let token = super::local_provisioner_tests::google_token(&f).await;
    let response = crate::router(f.app.clone())
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri("/v1/tenants/tenant-c/workspace?cascade=true")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        f.state.providers.lock().await.len(),
        2,
        "peer providers remain"
    );
    assert!(
        f.state
            .profiles
            .lock()
            .await
            .values()
            .all(|profile| profile.scope == "platform")
    );
    assert!(f.app.store.binding("tenant-c").expect("binding").is_none());
}

#[tokio::test]
async fn foreign_provider_on_later_page_prevents_provider_deletion() {
    let f = crate::test_fixture::fixture().await;
    let binding = seed(&f, "docker").await;
    f.state.providers.lock().await.insert(
        "docker/tenant-c/zzz-foreign".into(),
        Provider {
            metadata: Some(ObjectMeta {
                name: "zzz-foreign".into(),
                workspace: "tenant-other".into(),
                ..Default::default()
            }),
            ..Default::default()
        },
    );
    let error = remove_runtime(&f.app, &binding, true, tokio::time::Instant::now())
        .await
        .expect_err("foreign provider");
    assert_eq!(
        (error.0, error.1),
        (StatusCode::CONFLICT, "provider_ownership_mismatch")
    );
    assert!(f.state.provider_writes.lock().expect("writes").is_empty());
    assert_eq!(f.state.providers.lock().await.len(), 5);
}

#[tokio::test]
async fn provider_cleanup_resumes_after_partial_failure_and_preserves_noncascade() {
    let f = crate::test_fixture::fixture().await;
    let binding = seed(&f, "docker").await;
    remove_runtime(&f.app, &binding, false, tokio::time::Instant::now())
        .await
        .expect_err("normal deletion does not cascade");
    assert_eq!(f.state.providers.lock().await.len(), 4);
    f.state
        .provider_refusals
        .lock()
        .expect("refusals")
        .insert("docker/DeleteProviderProfile".into(), 14);
    remove_runtime(&f.app, &binding, true, tokio::time::Instant::now())
        .await
        .expect_err("profile cleanup interrupted");
    assert_eq!(f.state.providers.lock().await.len(), 1);
    f.state.provider_refusals.lock().expect("refusals").clear();
    remove_runtime(&f.app, &binding, true, tokio::time::Instant::now())
        .await
        .expect("resume profile cleanup");
    remove_runtime(&f.app, &binding, true, tokio::time::Instant::now())
        .await
        .expect("idempotent retry");
    assert_eq!(f.state.providers.lock().await.len(), 1);
    assert_eq!(f.state.profiles.lock().await.len(), 1);
}

#[tokio::test]
async fn catalog_profiles_are_preserved_even_when_visible_inside_the_workspace() {
    let f = crate::test_fixture::fixture().await;
    let binding = seed(&f, "docker").await;
    for (id, scope, source) in [
        ("platform-user", "platform", "user"),
        ("builtin-workspace", "workspace", "builtin"),
        ("source-workspace", "workspace", "interceptor/catalog"),
    ] {
        f.state.profiles.lock().await.insert(
            format!("docker/tenant-c/{id}"),
            ProviderProfile {
                id: id.into(),
                scope: scope.into(),
                source: source.into(),
                ..Default::default()
            },
        );
    }
    let mut client = admin_client(&f.app).await.expect("operator client");
    super::cleanup::remove_providers(&mut client, &binding)
        .await
        .expect("provider cleanup");
    let profiles = f.state.profiles.lock().await;
    assert_eq!(profiles.len(), 4, "only catalog profiles remain");
    assert!(profiles.values().all(|profile| profile.scope == "platform"
        || profile.source == "builtin"
        || profile.source.starts_with("interceptor/")));
}

#[tokio::test]
async fn missing_first_runtime_still_cleans_second_and_repeated_delete_succeeds() {
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;
    let mut f = crate::test_fixture::fixture().await;
    let binding = seed(&f, "standard").await;
    f.app.store.publish(binding).expect("publish binding");
    let mut config = f.app.config.as_ref().clone();
    config.standard_runtime = Some(crate::runtime::StandardRuntime {
        gateway_endpoint: f.standard_endpoint.clone(),
        sandbox_image: config.sandbox_image.clone(),
        sandbox_resource_profile: config.sandbox_resource_profile,
        owner_placements: config.owner_placements.clone(),
        owner_policies: config.owner_policies.clone(),
    });
    f.app.config = Arc::new(config);
    f.state
        .provider_refusals
        .lock()
        .expect("refusals")
        .insert("docker/ListSandboxTemplates".into(), 5);
    let token = super::local_provisioner_tests::google_token(&f).await;
    for _ in 0..2 {
        let response = crate::router(f.app.clone())
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/v1/tenants/tenant-c/workspace?cascade=true")
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
    }
    assert_eq!(
        f.state.providers.lock().await.len(),
        1,
        "only peer provider remains"
    );
    assert_eq!(
        f.state.profiles.lock().await.len(),
        1,
        "only platform profile remains"
    );
    assert!(f.app.store.binding("tenant-c").expect("binding").is_none());
}
