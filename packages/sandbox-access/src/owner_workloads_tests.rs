use crate::test_fixture::{Fixture, fixture, mint};
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use serde_json::Value;
use tower::ServiceExt;

const OWNER: &str = "tenant:tenant-a:owner";

/// The fixture tenant, enrolled with a lifecycle owner as every tenant now is.
async fn with_owner() -> Fixture {
    let fixture = fixture().await;
    let store = &fixture.app.store;
    let mut registration = store
        .registration("tenant-a")
        .expect("registration")
        .expect("enrolled tenant");
    registration.owner_subject = Some(OWNER.into());
    store
        .register_identity("tenant-a", &registration)
        .expect("owner registration");
    let mut binding = store
        .binding("tenant-a")
        .expect("binding")
        .expect("published binding");
    binding.owner_principal = Some(
        system_identity::Principal::new(&fixture.app.config.issuer, OWNER)
            .expect("owner principal")
            .gateway_subject(),
    );
    store.publish(binding).expect("owner binding");
    fixture
}

async fn refresh(fixture: &Fixture, token: Option<&str>) -> (StatusCode, Value) {
    let mut request = Request::builder().method("POST").uri("/v1/owner/workloads");
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let response = crate::router(fixture.app.clone())
        .oneshot(request.body(Body::empty()).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let body = to_bytes(response.into_body(), 65536).await.expect("body");
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

async fn template_version(fixture: &Fixture, template: &str) -> (String, String) {
    let templates = fixture.state.templates.lock().await;
    let template = &templates[&format!("tenant-a/{template}")];
    let image = template
        .spec
        .as_ref()
        .and_then(|spec| spec.workload.as_ref())
        .expect("workload")
        .image
        .clone();
    let version = template
        .metadata
        .as_ref()
        .expect("metadata")
        .resource_version
        .to_string();
    (image, version)
}

#[tokio::test]
async fn only_the_enrolled_owner_reads_its_workloads() {
    let fixture = with_owner().await;
    assert_eq!(refresh(&fixture, None).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(
        refresh(
            &fixture,
            Some(&mint(&fixture.state, "tenant:tenant-b:owner"))
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    // The runtime principal (the preview's identity) never converges owner templates.
    assert_eq!(
        refresh(&fixture, Some(&fixture.token)).await.0,
        StatusCode::FORBIDDEN
    );
    assert!(fixture.state.templates.lock().await.is_empty());
}

#[tokio::test]
async fn a_changed_owner_image_is_converged_and_reported_with_its_version() {
    let mut fixture = with_owner().await;
    let token = mint(&fixture.state, OWNER);
    let (status, first) = refresh(&fixture, Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(first["tenant_id"], "tenant-a");
    let placements = fixture.app.config.owner_placements.clone();
    let owners = first["owner_workloads"]
        .as_array()
        .expect("owner workloads");
    assert_eq!(owners.len(), placements.len());
    for placement in &placements {
        let (image, version) = template_version(&fixture, &placement.template).await;
        assert_eq!(image, placement.image);
        assert!(owners.contains(&serde_json::json!({
            "sandbox_image": image,
            "workload_template": placement.template,
            "workload_template_version": version,
        })));
    }

    // A release replaces the thread image only; access restarts with it.
    let thread = &placements[0].template;
    let mut config = fixture.app.config.as_ref().clone();
    config.owner_placements[0].image = format!(
        "registry.example/team/dashboard/next@sha256:{}",
        "f".repeat(64)
    );
    let next = config.owner_placements[0].image.clone();
    fixture.app.config = std::sync::Arc::new(config);
    // A replaced template is a new object; give the fixture a distinct version.
    fixture
        .state
        .templates
        .lock()
        .await
        .get_mut(&format!("tenant-a/{}", placements[1].template))
        .and_then(|template| template.metadata.as_mut())
        .expect("workspace template")
        .resource_version = 9;
    let (status, second) = refresh(&fixture, Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    let (image, version) = template_version(&fixture, thread).await;
    assert_eq!(image, next);
    assert_eq!(
        second["owner_workloads"],
        serde_json::json!([
            {"sandbox_image": next, "workload_template": thread, "workload_template_version": version},
            {"sandbox_image": placements[1].image, "workload_template": placements[1].template,
             "workload_template_version": "9"},
        ])
    );
}
