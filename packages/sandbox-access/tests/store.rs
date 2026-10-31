use std::fs;
use system_sandbox_access::{
    config::tenant_name,
    store::{Registration, Store},
};

#[test]
fn principals_keep_issuer_identity_and_cannot_move_between_tenants() {
    let directory = tempfile::tempdir().expect("valid test fixture");
    let store = Store::open(directory.path()).expect("valid test fixture");
    let principal = system_identity::Principal::new("https://identity.example", "agent")
        .expect("valid test fixture");
    let mut binding = store.prepare("tenant-a").expect("valid test fixture");
    binding.tenant_principal = principal.gateway_subject();
    store.publish(binding).expect("valid test fixture");
    store
        .publish(store.prepare("tenant-b").expect("valid test fixture"))
        .expect("valid test fixture");
    assert!(
        store
            .for_principal(&principal)
            .expect("valid test fixture")
            .is_none()
    );
    let registration = Registration {
        owner_subject: None,
        principal: principal.clone(),
        audience: "api".into(),
        issuer_ca_pem: None,
    };
    store
        .register_identity("tenant-a", &registration)
        .expect("valid test fixture");
    assert_eq!(
        store
            .for_principal(&principal)
            .expect("valid test fixture")
            .expect("valid test fixture")
            .tenant_id,
        "tenant-a"
    );
    assert!(store.register_identity("tenant-b", &registration).is_err());
    let foreign = system_identity::Principal::new("https://another.example", "agent")
        .expect("valid test fixture");
    assert!(
        store
            .for_principal(&foreign)
            .expect("valid test fixture")
            .is_none()
    );
    assert!(
        store
            .register_identity(
                "tenant-a",
                &Registration {
                    principal: foreign,
                    ..registration.clone()
                }
            )
            .is_err()
    );
    let overlapping = Registration {
        principal: system_identity::Principal::new(principal.issuer(), "new-runtime")
            .expect("valid test fixture"),
        owner_subject: Some(principal.subject().into()),
        audience: registration.audience.clone(),
        issuer_ca_pem: None,
    };
    assert!(store.register_identity("tenant-b", &overlapping).is_err());
    store.remove("tenant-a").expect("valid test fixture");
    assert!(
        store
            .for_principal(&principal)
            .expect("valid test fixture")
            .is_none()
    );
}

#[test]
fn placement_is_durable_and_deleted_tenants_cannot_return() {
    let directory = tempfile::tempdir().expect("valid test fixture");
    let store = Store::open(directory.path()).expect("valid test fixture");
    let binding = store.prepare("tenant-a").expect("valid test fixture");
    store.publish(binding.clone()).expect("valid test fixture");
    assert_eq!(
        Store::open(directory.path())
            .expect("valid test fixture")
            .prepare("tenant-a")
            .expect("valid test fixture"),
        binding
    );
    assert!(!directory.path().join("credentials").exists());
    store.remove("tenant-a").expect("valid test fixture");
    assert!(
        store
            .binding("tenant-a")
            .expect("valid test fixture")
            .is_none()
    );
    assert!(store.prepare("tenant-a").is_err());
}

#[test]
fn malformed_or_exposed_state_fails_closed() {
    let directory = tempfile::tempdir().expect("test fixture succeeds");
    let store = Store::open(directory.path()).expect("test fixture succeeds");
    store
        .publish(store.prepare("tenant").expect("test fixture succeeds"))
        .expect("test fixture succeeds");
    fs::write(directory.path().join("bindings.json"), b"invalid").expect("valid test fixture");
    assert!(Store::open(directory.path()).is_err());
    fs::remove_file(directory.path().join("bindings.json")).expect("valid test fixture");
    for id in ["../evil", "A", "-bad", "master", ""] {
        assert!(tenant_name(id).is_err());
    }
    let long = "a".repeat(63);
    let binding = store.prepare(&long).expect("test fixture succeeds");
    assert_eq!(binding.workspace_id, long);
    assert!(binding.sandbox_namespace.len() <= 63);
}

#[test]
fn standalone_store_is_an_operator_selected_single_foundry_boundary() {
    use system_sandbox_access::config::DeploymentProfile;
    let root = tempfile::tempdir().expect("private test state");
    assert!(
        Store::open(root.path())
            .expect("hosted store")
            .prepare("foundry")
            .is_err()
    );
    let store = Store::open_for_profile(root.path(), DeploymentProfile::StandaloneFoundry)
        .expect("explicit standalone store");
    let binding = store.prepare("foundry").expect("own workspace");
    assert_eq!(binding.workspace_id, "foundry");
    assert_eq!(binding.team_namespace, "team-foundry");
    assert_eq!(binding.sandbox_namespace, "sandbox-foundry");
    assert_eq!(binding.tenant_principal, "tenant:foundry");
    assert!(store.prepare("tenant-a").is_err());
    assert!(store.prepare("platform").is_err());
    store.publish(binding).expect("persist enrollment");
    assert!(
        Store::open(root.path()).is_err(),
        "hosted startup cannot adopt standalone state"
    );
    assert!(Store::open_for_profile(root.path(), DeploymentProfile::StandaloneFoundry).is_ok());
}
