use super::*;
use serde_json::json;
pub(super) fn fixture() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("registry")).unwrap();
    std::fs::create_dir(dir.path().join("ledger")).unwrap();
    let root = dir.path().canonicalize().unwrap();
    let config:Config=serde_json::from_value(json!({"schema_version":1,"listen":"127.0.0.1:0","scope":"local","token_file":root.join("token"),"registry_root":root.join("registry"),"ledger_dir":root.join("ledger"),"max_registry_bytes":100,"min_free_bytes":0,"lease_seconds":60})).unwrap();
    std::fs::write(&config.token_file, "a".repeat(32)).unwrap();
    (dir, Store::new(config).unwrap())
}
pub(super) fn identity(key: &str) -> Identity {
    serde_json::from_value(json!({"schema_version":1,"idempotency_key":key,"scope":"local","project_id":"p","run_id":"r","built_commit":"a".repeat(40),"recipe_hash":"b".repeat(64),"estimated_publish_bytes":60})).unwrap()
}
#[test]
fn pressure_idempotence_and_conflict() {
    let (_dir, store) = fixture();
    let first = store.reserve(identity("one"), 10).unwrap();
    assert_eq!(first.state, "admitted");
    assert_eq!(store.reserve(identity("one"), 11).unwrap().id, first.id);
    assert_eq!(store.reserve(identity("two"), 11).unwrap().state, "held");
    let mut changed = identity("one");
    changed.run_id = "other".into();
    assert!(store.reserve(changed, 11).is_err());
    store.transition(&first.id, "release", 12).unwrap();
    assert_eq!(
        store.reserve(identity("two"), 13).unwrap().state,
        "admitted"
    );
}
#[test]
fn expiry_restart_renew_and_revocation() {
    let (_dir, store) = fixture();
    let first = store.reserve(identity("one"), 10).unwrap();
    assert_eq!(
        store
            .transition(&first.id, "renew", 20)
            .unwrap()
            .lease_expiry,
        80
    );
    let restarted = Store::new(store.config.clone()).unwrap();
    assert_eq!(restarted.get(&first.id, 81).unwrap().state, "expired");
    assert!(restarted.transition(&first.id, "renew", 82).is_err());
    assert_eq!(
        restarted.reserve(identity("two"), 82).unwrap().state,
        "admitted"
    );
}
#[test]
fn concurrent_publications_are_serialized() {
    let (_dir, store) = fixture();
    let config = store.config.clone();
    let jobs: Vec<_> = (0..10)
        .map(|i| {
            let c = config.clone();
            std::thread::spawn(move || {
                Store::new(c)
                    .unwrap()
                    .reserve(identity(&format!("key-{i}")), 10)
                    .unwrap()
                    .state
            })
        })
        .collect();
    assert_eq!(
        jobs.into_iter()
            .filter(|j| j.thread().id() != std::thread::current().id())
            .map(|j| j.join().unwrap())
            .filter(|s| s == "admitted")
            .count(),
        1
    );
}
#[test]
fn refuses_symlink_registry_and_usage_links() {
    let (dir, store) = fixture();
    std::os::unix::fs::symlink(dir.path(), dir.path().join("registry/link")).unwrap();
    assert!(store.reserve(identity("one"), 10).is_err());
}
#[test]
fn usage_free_pressure_and_atomic_private_ledger() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, store) = fixture();
    std::fs::write(dir.path().join("registry/blob"), [0; 50]).unwrap();
    let held = store.reserve(identity("one"), 10).unwrap();
    assert_eq!(held.state, "held");
    assert_eq!(held.metering.used_bytes, 50);
    std::fs::remove_file(dir.path().join("registry/blob")).unwrap();
    assert_eq!(
        store.reserve(identity("one"), 11).unwrap().state,
        "admitted"
    );
    assert_eq!(
        std::fs::metadata(dir.path().join("ledger/reservations.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert_eq!(
        std::fs::metadata(dir.path().join("ledger"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    let mut config = store.config.clone();
    config.min_free_bytes = u64::MAX;
    let pressure = Store::new(config).unwrap();
    assert_eq!(
        pressure.reserve(identity("three"), 200).unwrap().state,
        "held"
    );
}
#[test]
fn invalid_identities_configuration_and_ledger_fail_closed() {
    let (dir, store) = fixture();
    for (field, value) in [
        ("scope", json!("foundry")),
        ("run_id", json!("../evil")),
        ("project_id", json!("")),
        ("built_commit", json!("latest")),
        ("recipe_hash", json!("abc")),
        ("estimated_publish_bytes", json!(0)),
        ("estimated_publish_bytes", json!(101)),
        ("schema_version", json!(2)),
    ] {
        let mut v = serde_json::to_value(identity("one")).unwrap();
        v[field] = value;
        assert!(
            store
                .reserve(serde_json::from_value(v).unwrap(), 10)
                .is_err()
        );
    }
    let mut config = store.config.clone();
    config.lease_seconds = 1;
    assert!(Store::new(config).is_err());
    let mut config = store.config.clone();
    config.ledger_dir = config.registry_root.clone();
    assert!(Store::new(config).is_err());
    std::fs::write(dir.path().join("ledger/reservations.json"), "broken").unwrap();
    assert!(store.reserve(identity("one"), 10).is_err());
    std::fs::remove_file(dir.path().join("ledger/reservations.json")).unwrap();
    std::os::unix::fs::symlink(
        dir.path().join("token"),
        dir.path().join("ledger/reservations.json"),
    )
    .unwrap();
    assert!(store.reserve(identity("one"), 10).is_err());
}
#[test]
fn release_is_idempotent_terminal_and_clock_boundaries() {
    let (_dir, store) = fixture();
    let first = store.reserve(identity("one"), 10).unwrap();
    assert!(store.get("missing", 11).is_err());
    assert!(store.transition(&first.id, "unknown", 11).is_err());
    let released = store.transition(&first.id, "release", 12).unwrap();
    assert_eq!(released.state, "released");
    assert_eq!(
        store.transition(&first.id, "release", 13).unwrap().state,
        "released"
    );
    assert_eq!(
        store.reserve(identity("one"), 14).unwrap().state,
        "released"
    );
    assert!(store.transition(&first.id, "renew", 15).is_err());
    assert!(store.reserve(identity("two"), u64::MAX).is_err());
}
