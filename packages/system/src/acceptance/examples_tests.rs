use super::*;
use serde_json::json;

#[test]
fn identity_requires_all_three_exact_values() {
    let good = json!({"project":"notes","built_commit":"tested-commit","image_digest":"sha256:tested-image"});
    assert!(validate_identity("notes", &good.to_string()).is_ok());
    for key in ["project", "built_commit", "image_digest"] {
        let mut bad = good.clone();
        bad[key] = json!("wrong");
        assert!(validate_identity("notes", &bad.to_string()).is_err());
    }
    assert!(validate_identity("notes", "not json").is_err());
}

#[test]
fn malformed_response_needs_bad_request_status_and_bounded_line() {
    assert!(validate_bad_request(b"HTTP/1.1 400 Bad Request\r\n").is_ok());
    assert!(validate_bad_request(b"HTTP/1.1 200 OK\r\n400 Bad Request").is_err());
    assert!(validate_bad_request(b"HTTP/1.1 400 Bad Request").is_err());
}

#[test]
fn missing_example_binaries_do_not_report_success() {
    let dir = tempfile::tempdir().unwrap();
    assert!(run(dir.path()).is_err());
}

#[test]
#[ignore = "requires built native example binaries in SYSTEM_EXAMPLE_BIN_DIR"]
fn native_example_http_acceptance() {
    let directory = std::env::var_os("SYSTEM_EXAMPLE_BIN_DIR").expect(
        "SYSTEM_EXAMPLE_BIN_DIR must name the directory containing hello, calculator, and notes",
    );
    let result = run(Path::new(&directory)).expect("native example HTTP acceptance failed");
    assert_eq!(result["verified"], true);
    assert_eq!(result["projects"].as_array().unwrap().len(), 3);
    assert_eq!(result["projects"][2]["project"], "notes");
    assert_eq!(result["projects"][2]["persistence"], true);
}
