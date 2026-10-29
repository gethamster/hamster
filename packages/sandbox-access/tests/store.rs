use std::{fs, os::unix::fs::PermissionsExt};
use system_sandbox_access::{config::tenant_name, store::Store};

#[tokio::test]
async fn credentials_are_isolated_durable_and_revoked_on_deletion() {
    let directory = tempfile::tempdir().expect("test fixture succeeds");
    let store = Store::open(directory.path()).expect("test fixture succeeds");
    let a = store.prepare("tenant-a").expect("test fixture succeeds");
    let token_a = store.credential("tenant-a").expect("test fixture succeeds");
    assert!(
        store
            .authenticate(&token_a)
            .expect("test fixture succeeds")
            .is_none(),
        "prepared secret is not enrolled authority"
    );
    store.publish(a.clone()).expect("test fixture succeeds");
    let b = store.prepare("tenant-b").expect("test fixture succeeds");
    store.publish(b.clone()).expect("test fixture succeeds");
    assert_eq!(
        store.authenticate(&token_a).expect("test fixture succeeds"),
        Some(a.clone())
    );
    assert_ne!(
        token_a,
        store.credential("tenant-b").expect("test fixture succeeds")
    );
    assert_eq!(
        store.prepare("tenant-a").expect("test fixture succeeds"),
        a,
        "uncertain enrollment retry preserves token"
    );
    let persisted =
        fs::read_to_string(directory.path().join("bindings.json")).expect("test fixture succeeds");
    assert!(!persisted.contains(&token_a));
    let reopened = Store::open(directory.path()).expect("test fixture succeeds");
    assert_eq!(
        reopened
            .authenticate(&token_a)
            .expect("test fixture succeeds"),
        Some(a)
    );
    store.remove("tenant-a").expect("test fixture succeeds");
    assert!(
        store
            .authenticate(&token_a)
            .expect("test fixture succeeds")
            .is_none()
    );
    assert!(
        store.prepare("tenant-a").is_err(),
        "deleted tenant identifiers do not resurrect stale authority"
    );
    assert_eq!(
        store
            .authenticate(&store.credential("tenant-b").expect("test fixture succeeds"))
            .expect("test fixture succeeds"),
        Some(b)
    );
}

#[test]
fn malformed_or_exposed_state_fails_closed() {
    let directory = tempfile::tempdir().expect("test fixture succeeds");
    let store = Store::open(directory.path()).expect("test fixture succeeds");
    store
        .publish(store.prepare("tenant").expect("test fixture succeeds"))
        .expect("test fixture succeeds");
    let file = fs::read_dir(directory.path().join("credentials"))
        .expect("test fixture succeeds")
        .next()
        .expect("test fixture succeeds")
        .expect("test fixture succeeds")
        .path();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).expect("test fixture succeeds");
    assert!(Store::open(directory.path()).is_err());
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
