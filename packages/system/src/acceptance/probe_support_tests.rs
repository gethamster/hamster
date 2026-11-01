use super::*;
use serde_json::json;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
};

#[test]
fn credentials_are_scoped_and_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("credentials.json");
    fs::write(&path, r#"{"scope":"local","human":"private"}"#).unwrap();
    assert_eq!(
        credentials(dir.path(), "local").unwrap()["human"],
        "private"
    );
    assert!(credentials(dir.path(), "standalone").is_err());
    fs::write(&path, "x".repeat(1024 * 1024 + 1)).unwrap();
    assert!(
        credentials(dir.path(), "local")
            .unwrap_err()
            .to_string()
            .contains("limit")
    );
}

#[test]
fn receipts_are_private_and_do_not_clobber_or_follow_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    let receipt = dir.path().join("nested/receipt.json");
    write_receipt(&receipt, &json!({"verified":true}), false).unwrap();
    assert_eq!(
        fs::metadata(&receipt).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(receipt.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert!(write_receipt(&receipt, &json!({"verified":false}), false).is_err());
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&receipt).unwrap()).unwrap()["verified"],
        true
    );
    write_receipt(&receipt, &json!({"verified":false}), true).unwrap();
    let link = dir.path().join("link.json");
    symlink(&receipt, &link).unwrap();
    assert!(write_receipt(&link, &json!({}), true).is_err());
}

#[test]
fn subprocess_failures_are_bounded_and_redact_stderr() {
    let mut success = Command::new("sh");
    success.args(["-c", "printf verified"]);
    assert_eq!(
        execute(success, Duration::from_secs(2)).unwrap(),
        b"verified"
    );
    let mut failure = Command::new("sh");
    failure.args(["-c", "echo private-token >&2; exit 8"]);
    assert!(
        !execute(failure, Duration::from_secs(2))
            .unwrap_err()
            .to_string()
            .contains("private-token")
    );
    let mut hang = Command::new("sh");
    hang.args(["-c", "sleep 20"]);
    assert!(
        execute(hang, Duration::from_millis(25))
            .unwrap_err()
            .to_string()
            .contains("timed out")
    );
}

#[test]
fn oversized_command_output_and_invalid_credentials_are_rejected() {
    let mut output = Command::new("head");
    output.args(["-c", "1048577", "/dev/zero"]);
    assert!(
        execute(output, Duration::from_secs(2))
            .unwrap_err()
            .to_string()
            .contains("limit")
    );
    for value in [
        json!({}),
        json!({"human":""}),
        json!({"human":"line\nbreak"}),
        json!({"human":42}),
    ] {
        assert!(token(&value, "human").is_err());
    }
}
