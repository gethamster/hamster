use serde_json::json;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    process::Command,
    time::Duration,
};
use system_setup::faults;
#[test]
fn stable_scope_rejects_installation_names_and_traversal() {
    for key in ["", "../local", "local/fault", "a b", &"a".repeat(129)] {
        assert!(faults::fixture_name(key).is_err());
    }
    assert_eq!(
        faults::fixture_name("retry-1").unwrap(),
        faults::fixture_name("retry-1").unwrap()
    );
    assert!(
        faults::fixture_name("retry-1")
            .unwrap()
            .starts_with("system-fault-")
    );
}
#[test]
fn images_must_be_pinned_and_never_use_credentials() {
    assert!(
        faults::pinned_image(&format!(
            "localhost:17450/system/deliver@sha256:{}",
            "a".repeat(64)
        ))
        .is_ok()
    );
    for image in [
        "image:latest",
        "https://registry/image@sha256:abc",
        "user:password@registry/image",
        "image@sha256:../",
    ] {
        assert!(faults::pinned_image(image).is_err());
    }
}
#[test]
fn receipt_is_private_atomic_and_rejects_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("result.json");
    faults::private_json(&path, &json!({"state":"running"})).unwrap();
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    faults::private_json(&path, &json!({"state":"failed"})).unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&fs::read(&path).unwrap()).unwrap()["state"],
        "failed"
    );
    fs::remove_file(&path).unwrap();
    symlink(dir.path().join("victim"), &path).unwrap();
    assert!(faults::private_json(&path, &json!({})).is_err());
}
#[test]
fn command_timeout_is_bounded_and_errors_withhold_secrets() {
    let mut slow = Command::new("sh");
    slow.args(["-c", "sleep 30"]);
    let start = std::time::Instant::now();
    assert!(faults::bounded(slow, Duration::from_millis(50)).is_err());
    assert!(start.elapsed() < Duration::from_secs(2));
    let mut bad = Command::new("sh");
    bad.args(["-c", "echo secret-token; echo password >&2; exit 1"]);
    let error = faults::bounded(bad, Duration::from_secs(1))
        .unwrap_err()
        .to_string();
    assert!(!error.contains("secret-token") && !error.contains("password"));
}
#[test]
fn resource_label_mismatch_prevents_cleanup() {
    assert!(
        faults::owned(
            &json!({"Config":{"Labels":{"system.fault.owner":"expected"}}}),
            "expected"
        )
        .is_ok()
    );
    assert!(
        faults::owned(
            &json!({"Config":{"Labels":{"system.fault.owner":"another"}}}),
            "expected"
        )
        .is_err()
    );
    assert!(faults::owned(&json!({}), "expected").is_err());
}
#[test]
fn completion_requires_every_actual_case_and_explicit_recovery_evidence() {
    let mut receipt = json!({"cases":{
        "interrupted_worker":{"verified":true,"account_reservations_released":true},
        "release_failures":{"verified":true},
        "admission_pressure":{"verified":true,"existing_digest_reuse_verified":true},
        "browser_authorization":{"verified":true,"lost_submission_reconciled":true,"lost_feedback_reconciled":true,"stale_controls_rejected":true,"uncertain_reload_reconciled":true}
    }});
    faults::verify_cases(&receipt).unwrap();
    for field in [
        "account_reservations_released",
        "existing_digest_reuse_verified",
        "stale_controls_rejected",
        "uncertain_reload_reconciled",
    ] {
        let owner = match field {
            "account_reservations_released" => "interrupted_worker",
            "existing_digest_reuse_verified" => "admission_pressure",
            _ => "browser_authorization",
        };
        receipt["cases"][owner][field] = json!(false);
        assert!(
            faults::verify_cases(&receipt).is_err(),
            "missing {field} passed"
        );
        receipt["cases"][owner][field] = json!(true);
    }
    receipt["cases"]["release_failures"]["verified"] = json!(false);
    assert!(faults::verify_cases(&receipt).is_err());
}
