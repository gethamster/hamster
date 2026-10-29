use super::*;
use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use tower::ServiceExt;
#[path = "snapshot_gateway.rs"]
mod gateway;
use gateway::Gateway;

async fn get(g: &Gateway, tenant: &str) -> (StatusCode, Value) {
    let token = g.token().await;
    let response = crate::router(g.app.clone())
        .oneshot(
            Request::builder()
                .uri(format!("/v1/tenants/{tenant}/workspace"))
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .expect("isolated test fixture"),
        )
        .await
        .expect("isolated test fixture");
    assert_eq!(
        response
            .headers()
            .get("cache-control")
            .expect("isolated test fixture"),
        "no-store"
    );
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 65536)
        .await
        .expect("isolated test fixture");
    (
        status,
        serde_json::from_slice(&bytes).expect("isolated test fixture"),
    )
}
fn error(result: Result<Value, ApiError>, code: &str) {
    assert_eq!(result.expect_err("request must fail closed").1, code);
}
#[tokio::test]
async fn authenticated_snapshot_hashes_real_reads_without_mutation() {
    let g = Gateway::new().await;
    let before =
        std::fs::read(g.app.config.state_dir.join("bindings.json")).expect("isolated test fixture");
    let (status, mut value) = get(&g, "tenant-a").await;
    assert_eq!(status, StatusCode::OK, "{value}");
    let digest = value
        .as_object_mut()
        .expect("isolated test fixture")
        .remove("snapshot_sha256")
        .expect("isolated test fixture");
    assert_eq!(digest, fingerprint(&value).expect("isolated test fixture"));
    assert_eq!(value["schema_version"], 1);
    assert_eq!(value["workspace"]["resource_version"], "7");
    assert_eq!(value["workload_template_version"], "9");
    assert_eq!(
        value["service_token_sha256"],
        g.app
            .store
            .binding("tenant-a")
            .expect("isolated test fixture")
            .expect("isolated test fixture")
            .token_sha256
    );
    assert_eq!(
        value["gateway_ca_sha256"],
        hash(&std::fs::read(&g.app.config.private_ca_file).expect("isolated test fixture"))
    );
    assert!(
        !value.to_string().contains(
            &g.app
                .store
                .credential("tenant-a")
                .expect("isolated test fixture")
        )
    );
    assert!(!value.to_string().contains("BEGIN CERTIFICATE"));
    let (_, repeat) = get(&g, "tenant-a").await;
    assert_eq!(repeat["snapshot_sha256"], digest);
    assert_eq!(
        before,
        std::fs::read(g.app.config.state_dir.join("bindings.json")).expect("isolated test fixture")
    );
    let calls = g.data.lock().expect("isolated test fixture").calls.clone();
    assert_eq!(
        calls,
        vec![
            "GetWorkspace",
            "ListWorkspaceMembers",
            "GetSandboxTemplate",
            "GetWorkspace",
            "ListWorkspaceMembers",
            "GetSandboxTemplate",
            "GetWorkspace",
            "ListWorkspaceMembers",
            "GetSandboxTemplate",
            "GetWorkspace",
            "ListWorkspaceMembers",
            "GetSandboxTemplate",
        ]
    );
}

#[tokio::test]
async fn network_snapshot_requires_exact_policy_admin_and_hashes_all_actual_roles() {
    let mut gateway = Gateway::new().await;
    let default = snapshot(&gateway.app, "tenant-a")
        .await
        .expect("default user-only snapshot");
    let binding = gateway
        .app
        .store
        .binding("tenant-a")
        .expect("binding store")
        .expect("binding");
    let network_members =
        provision::expected_members(&binding, true, crate::config::DeploymentProfile::Hosted)
            .expect("scoped memberships");
    gateway.data.lock().expect("fixture data").members.members = network_members.clone();
    error(
        snapshot(&gateway.app, "tenant-a").await,
        "membership_mismatch",
    );
    gateway.app.config = std::sync::Arc::new(crate::config::Config {
        network_profile_file: Some(gateway.fixture._dir.path().join("network.json")),
        network_profile: Some(crate::network_profile::Profile::empty()),
        ..gateway.app.config.as_ref().clone()
    });
    let network = snapshot(&gateway.app, "tenant-a")
        .await
        .expect("managed network memberships");
    assert_eq!(
        network["workspace"]["members"],
        json!([
            {"principal_subject":"tenant:tenant-a","role":"user"},
            {"principal_subject":"tenant:tenant-a:network-policy","role":"admin"}
        ])
    );
    assert_ne!(
        network["snapshot_sha256"], default["snapshot_sha256"],
        "membership authority is part of adoption evidence"
    );
    gateway.data.lock().expect("fixture data").members.members[1].role = WorkspaceRole::User as i32;
    error(
        snapshot(&gateway.app, "tenant-a").await,
        "membership_mismatch",
    );
    gateway.data.lock().expect("fixture data").members.members = network_members;
    gateway.data.lock().expect("fixture data").members.members[0].role =
        WorkspaceRole::Admin as i32;
    error(
        snapshot(&gateway.app, "tenant-a").await,
        "membership_mismatch",
    );
}
#[tokio::test]
async fn only_missing_store_binding_is_reported_absent() {
    let g = Gateway::new().await;
    let (status, missing) = get(&g, "absent").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing["error"]["code"], "workspace_binding_not_found");
    assert!(
        g.data
            .lock()
            .expect("isolated test fixture")
            .calls
            .is_empty()
    );
    assert!(
        g.app
            .store
            .binding("absent")
            .expect("isolated test fixture")
            .is_none()
    );
    assert_eq!(get(&g, "bad..tenant").await.0, StatusCode::BAD_REQUEST);
    g.data.lock().expect("isolated test fixture").fail = Some(("GetWorkspace", 5));
    error(snapshot(&g.app, "tenant-a").await, "workspace_missing");
    g.data.lock().expect("isolated test fixture").fail = Some(("GetWorkspace", 12));
    error(
        snapshot(&g.app, "tenant-a").await,
        "workspace_lookup_failed",
    );
    {
        let mut d = g.data.lock().expect("isolated test fixture");
        d.fail = None;
        d.workspace = None;
    }
    error(snapshot(&g.app, "tenant-a").await, "invalid_workspace");
    g.stop();
    error(snapshot(&g.app, "tenant-a").await, "gateway_unavailable");
}
#[tokio::test]
async fn workspace_and_member_drift_fail_closed() {
    let g = Gateway::new().await;
    let valid = g.data.lock().expect("isolated test fixture").clone();
    {
        let mut d = g.data.lock().expect("isolated test fixture");
        d.workspace
            .as_mut()
            .expect("isolated test fixture")
            .status
            .as_mut()
            .expect("isolated test fixture")
            .phase = 0;
    }
    error(snapshot(&g.app, "tenant-a").await, "workspace_mismatch");
    *g.data.lock().expect("isolated test fixture") = valid.clone();
    g.data
        .lock()
        .expect("isolated test fixture")
        .workspace
        .as_mut()
        .expect("isolated test fixture")
        .metadata
        .as_mut()
        .expect("isolated test fixture")
        .labels
        .clear();
    error(snapshot(&g.app, "tenant-a").await, "workspace_mismatch");
    *g.data.lock().expect("isolated test fixture") = valid.clone();
    g.data
        .lock()
        .expect("isolated test fixture")
        .members
        .members[0]
        .role = WorkspaceRole::Admin as i32;
    error(snapshot(&g.app, "tenant-a").await, "membership_mismatch");
    *g.data.lock().expect("isolated test fixture") = valid.clone();
    let foreign = WorkspaceMember {
        principal_subject: "tenant:other".into(),
        role: WorkspaceRole::User as i32,
        ..Default::default()
    };
    g.data
        .lock()
        .expect("isolated test fixture")
        .members
        .members
        .push(foreign);
    error(snapshot(&g.app, "tenant-a").await, "membership_mismatch");
    *g.data.lock().expect("isolated test fixture") = valid.clone();
    g.data
        .lock()
        .expect("isolated test fixture")
        .members
        .next_page_token = "more".into();
    error(snapshot(&g.app, "tenant-a").await, "membership_mismatch");
    *g.data.lock().expect("isolated test fixture") = valid.clone();
    g.data.lock().expect("isolated test fixture").fail = Some(("ListWorkspaceMembers", 14));
    error(
        snapshot(&g.app, "tenant-a").await,
        "membership_lookup_failed",
    );
    *g.data.lock().expect("isolated test fixture") = valid;
    g.data.lock().expect("isolated test fixture").drift = true;
    error(snapshot(&g.app, "tenant-a").await, "workspace_changed");
}
#[tokio::test]
async fn missing_or_modified_template_is_never_repaired() {
    let g = Gateway::new().await;
    let valid = g.data.lock().expect("isolated test fixture").clone();
    g.data.lock().expect("isolated test fixture").fail = Some(("GetSandboxTemplate", 5));
    error(snapshot(&g.app, "tenant-a").await, "template_missing");
    *g.data.lock().expect("isolated test fixture") = valid.clone();
    g.data.lock().expect("isolated test fixture").fail = Some(("GetSandboxTemplate", 14));
    error(snapshot(&g.app, "tenant-a").await, "template_lookup_failed");
    *g.data.lock().expect("isolated test fixture") = valid.clone();
    g.data.lock().expect("isolated test fixture").template = None;
    error(
        snapshot(&g.app, "tenant-a").await,
        "invalid_template_response",
    );
    *g.data.lock().expect("isolated test fixture") = valid;
    g.data
        .lock()
        .expect("isolated test fixture")
        .template
        .as_mut()
        .expect("isolated test fixture")
        .spec
        .as_mut()
        .expect("isolated test fixture")
        .workload
        .as_mut()
        .expect("isolated test fixture")
        .image = "untrusted:latest".into();
    error(snapshot(&g.app, "tenant-a").await, "template_mismatch");
}
#[tokio::test]
async fn local_credential_or_trust_corruption_fails_before_gateway() {
    let g = Gateway::new().await;
    let mut binding = g
        .app
        .store
        .binding("tenant-a")
        .expect("isolated test fixture")
        .expect("isolated test fixture");
    binding.token_sha256 = "0".repeat(64);
    replace_binding(&g, binding.clone());
    error(snapshot(&g.app, "tenant-a").await, "binding_invalid");
    binding.token_sha256 = hash(
        g.app
            .store
            .credential("tenant-a")
            .expect("isolated test fixture")
            .as_bytes(),
    );
    binding.foundry_ca_pem = None;
    replace_binding(&g, binding.clone());
    error(
        snapshot(&g.app, "tenant-a").await,
        "foundry_trust_unavailable",
    );
    binding.foundry_ca_pem = Some("invalid".into());
    replace_binding(&g, binding.clone());
    error(snapshot(&g.app, "tenant-a").await, "trust_invalid");
    binding.foundry_ca_pem = Some(
        std::fs::read_to_string(&g.app.config.private_ca_file).expect("isolated test fixture"),
    );
    replace_binding(&g, binding);
    std::fs::remove_file(&g.app.config.private_ca_file).expect("isolated test fixture");
    error(snapshot(&g.app, "tenant-a").await, "trust_unavailable");
    assert!(
        g.data
            .lock()
            .expect("isolated test fixture")
            .calls
            .is_empty()
    );
}
#[test]
fn canonical_hash_sorts_nested_keys_and_preserves_utf8() {
    let value = json!({"z":[{"ø":"λ","a":2}],"a":1});
    assert_eq!(
        fingerprint(&value).expect("isolated test fixture"),
        hash("{\"a\":1,\"z\":[{\"a\":2,\"ø\":\"λ\"}]}".as_bytes())
    );
}

fn replace_binding(g: &Gateway, binding: Binding) {
    let records = std::collections::BTreeMap::from([(binding.tenant_id.clone(), binding)]);
    std::fs::write(
        g.app.config.state_dir.join("bindings.json"),
        serde_json::to_vec(&records).expect("isolated test fixture"),
    )
    .expect("isolated test fixture");
}

#[tokio::test]
async fn membership_changes_without_workspace_version_fail_closed() {
    let g = Gateway::new().await;
    g.data.lock().expect("fixture lock").member_drift = true;
    error(snapshot(&g.app, "tenant-a").await, "workspace_changed");
    assert_eq!(
        g.data
            .lock()
            .expect("fixture lock")
            .workspace
            .as_ref()
            .expect("workspace")
            .metadata
            .as_ref()
            .expect("metadata")
            .resource_version,
        7
    );
}
#[tokio::test]
async fn template_changes_without_workspace_version_fail_closed() {
    let g = Gateway::new().await;
    g.data.lock().expect("fixture lock").template_drift = true;
    error(snapshot(&g.app, "tenant-a").await, "workspace_changed");
    assert_eq!(
        g.data
            .lock()
            .expect("fixture lock")
            .workspace
            .as_ref()
            .expect("workspace")
            .metadata
            .as_ref()
            .expect("metadata")
            .resource_version,
        7
    );
}
