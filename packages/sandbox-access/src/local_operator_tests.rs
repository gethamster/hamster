use crate::config::{Config, DeploymentProfile, SandboxResourceProfile};
use serde_json::json;

pub(super) fn local_value() -> serde_json::Value {
    json!({"deployment_profile":"standalone-local","listen":"127.0.0.1:17420","issuer":"https://127.0.0.1:17421","audience":"openshell-cli","gateway_endpoint":"https://127.0.0.1:29670","sandbox_image":format!("registry.example/guest@sha256:{}","a".repeat(64)),"sandbox_resource_profile":"local-1cpu-2gib","foundry_endpoint_template":"https://127.0.0.1:17411/internal/sandbox/authorize","state_dir":"/private/access/state","signing_key_file":"/private/access/signing-key.pem","jwks_file":"/private/access/jwks.json","signing_key_id":"local","private_ca_file":"/private/access/ca.pem","admin_client_cert_file":"/private/access/operator.pem","admin_client_key_file":"/private/access/operator-key.pem"})
}
#[test]
fn portable_local_profile_has_no_google_dependency_and_only_local_authority() {
    let config: Config = serde_json::from_value(local_value()).expect("explicit local profile");
    config
        .validate()
        .expect("local owner enrollment without Google");
    assert_eq!(
        config
            .deployment_profile
            .tenant_name("local")
            .expect("local"),
        "local"
    );
    assert!(config.deployment_profile.tenant_name("foundry").is_err());
    assert!(config.deployment_profile.tenant_name("tenant-a").is_err());
    assert_eq!(
        config.deployment_profile,
        DeploymentProfile::StandaloneLocal
    );
    assert_eq!(
        config.sandbox_resource_profile,
        SandboxResourceProfile::Local1Cpu2Gib
    );
}
#[test]
fn google_enrollment_remains_required_for_every_remote_profile() {
    let mut value = local_value();
    value["deployment_profile"] = json!("hosted");
    value["foundry_endpoint_template"] =
        json!("https://studio.{tenant}.internal/internal/sandbox/authorize");
    let hosted: Config = serde_json::from_value(value).expect("schema");
    assert!(hosted.validate().is_err());
}

#[test]
fn local_profile_rejects_cloud_identity_network_admin_and_endpoint_overrides() {
    for (field, value) in [
        ("google_audience", json!("https://accounts.google.com")),
        (
            "provisioner_emails",
            json!(["operator@example.iam.gserviceaccount.com"]),
        ),
        ("listen", json!("0.0.0.0:17420")),
        ("issuer", json!("https://attacker.example")),
        ("gateway_endpoint", json!("https://127.0.0.1:29671")),
        (
            "foundry_endpoint_template",
            json!("https://localhost:17411/internal/sandbox/authorize"),
        ),
        ("sandbox_resource_profile", json!("hosted-2cpu-4gib")),
    ] {
        let mut v = local_value();
        v[field] = value;
        assert!(
            serde_json::from_value::<Config>(v)
                .expect("schema")
                .validate()
                .is_err(),
            "accepted {field}"
        );
    }
}
#[tokio::test]
async fn local_http_has_no_privileged_enrollment_removal_or_snapshot_route() {
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;
    let fixture = crate::test_fixture::fixture().await;
    let app = crate::App {
        config: std::sync::Arc::new(Config {
            deployment_profile: DeploymentProfile::StandaloneLocal,
            ..fixture.app.config.as_ref().clone()
        }),
        ..fixture.app.clone()
    };
    let router = crate::router(app);
    for method in ["PUT", "DELETE", "GET"] {
        assert_eq!(
            router
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri("/v1/tenants/local/workspace")
                        .body(Body::empty())
                        .expect("request")
                )
                .await
                .expect("response")
                .status(),
            StatusCode::NOT_FOUND
        );
    }
    assert_eq!(
        router
            .oneshot(
                Request::builder()
                    .uri("/health")
                    .body(Body::empty())
                    .expect("health")
            )
            .await
            .expect("response")
            .status(),
        StatusCode::NO_CONTENT
    );
}

/// Temporary real mTLS gateway fixture for the production reconciliation operation.
/// This is component validation, not evidence of an activated local installation.
#[tokio::test]
async fn production_local_enrollment_is_idempotent_user_only_and_revocable() {
    use crate::{App, provision, store::Store};
    let f = crate::test_fixture::fixture().await;
    let config = Config {
        deployment_profile: DeploymentProfile::StandaloneLocal,
        sandbox_resource_profile: SandboxResourceProfile::Local1Cpu2Gib,
        network_profile_file: None,
        network_profile: None,
        state_dir: f._dir.path().join("local-state"),
        ..f.app.config.as_ref().clone()
    };
    let app = App {
        store: Store::open_for_profile(&config.state_dir, config.deployment_profile)
            .expect("local private store"),
        config: std::sync::Arc::new(config),
        ..f.app.clone()
    };
    let ca = std::fs::read_to_string(&app.config.private_ca_file).expect("fixture public CA");
    let input = || provision::Enrollment {
        foundry_ca_pem: Some(ca.clone()),
        ..Default::default()
    };
    let first = provision::enroll_workspace(&app, "local", input())
        .await
        .expect("owned local enrollment");
    let token = first.service_token.clone();
    let receipt = crate::local_operator::enrollment_receipt(&app, first);
    let json = serde_json::to_value(&receipt).expect("nonsecret receipt");
    assert!(json.get("service_token").is_none());
    assert!(!json.to_string().contains(&token));
    assert_eq!(receipt.workspace_id, "local");
    assert_eq!(receipt.team_namespace, "team-local");
    assert_eq!(receipt.sandbox_namespace, "sandbox-local");
    assert_eq!(
        std::fs::read_to_string(&receipt.credential_file).expect("private credential"),
        token
    );
    let retry = provision::enroll_workspace(&app, "local", input())
        .await
        .expect("idempotent retry");
    assert_eq!(retry.service_token, token);
    let members = f.state.members.lock().await;
    assert_eq!(members["local"].len(), 1);
    assert_eq!(members["local"][0].principal_subject, "tenant:local");
    assert_eq!(
        members["local"][0].role,
        crate::proto::openshell::v1::WorkspaceRole::User as i32
    );
    drop(members);
    let resources = f.state.templates.lock().await["local/system-agent"]
        .spec
        .as_ref()
        .expect("spec")
        .workload
        .as_ref()
        .expect("workload")
        .resources
        .clone()
        .expect("resources");
    assert_eq!(resources.cpu, "1");
    assert_eq!(resources.memory, "2Gi");
    provision::remove_workspace(&app, "local")
        .await
        .expect("owned empty cleanup");
    assert!(app.store.authenticate(&token).expect("lookup").is_none());
    assert!(!receipt.credential_file.exists());
    assert!(
        provision::enroll_workspace(&app, "local", input())
            .await
            .is_err(),
        "revoked tenant cannot resurrect"
    );
}
#[tokio::test]
async fn local_enrollment_cannot_adopt_a_foreign_workspace() {
    use crate::{App, proto::openshell::v1::CreateWorkspaceRequest, provision, store::Store};
    let f = crate::test_fixture::fixture().await;
    let config = Config {
        deployment_profile: DeploymentProfile::StandaloneLocal,
        sandbox_resource_profile: SandboxResourceProfile::Local1Cpu2Gib,
        state_dir: f._dir.path().join("foreign-state"),
        ..f.app.config.as_ref().clone()
    };
    let app = App {
        store: Store::open_for_profile(&config.state_dir, config.deployment_profile)
            .expect("store"),
        config: std::sync::Arc::new(config),
        ..f.app.clone()
    };
    provision::admin_client(&app)
        .await
        .expect("verified operator")
        .create_workspace(CreateWorkspaceRequest {
            name: "local".into(),
            labels: Default::default(),
            request_id: String::new(),
        })
        .await
        .expect("foreign fixture workspace");
    let input = provision::Enrollment {
        foundry_ca_pem: Some(std::fs::read_to_string(&app.config.private_ca_file).expect("CA")),
        ..Default::default()
    };
    let error = provision::enroll_workspace(&app, "local", input)
        .await
        .expect_err("foreign workspace cannot be adopted");
    assert_eq!(error.1, "workspace_not_owned");
    assert!(app.store.binding("local").expect("store").is_none());
    assert!(f.state.members.lock().await.get("local").is_none());
}
