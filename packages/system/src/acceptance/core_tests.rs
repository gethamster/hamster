use super::*;
use std::{net::TcpListener, thread};

fn setup(scope: &str) -> (tempfile::TempDir, Acceptance) {
    let directory = tempfile::tempdir().unwrap();
    write_private(&directory.path().join("credentials.json"),&json!({"scope":scope,"human":"private-token-never-in-output-123456","signals":"signals-token-private-123456789"})).unwrap();
    let acceptance = Acceptance::new(
        scope,
        if scope == "local" { "hello" } else { "system" },
        directory.path(),
        "test",
    )
    .unwrap();
    (directory, acceptance)
}
#[test]
fn rejects_scope_and_corrupted_receipt_before_transport() {
    let (directory, acceptance) = setup("local");
    assert!(Acceptance::new("standalone", "system", directory.path(), "test").is_err());
    assert!(Acceptance::new("local", "hello", directory.path(), "../test").is_err());
    let mut receipt = acceptance.receipt;
    receipt["projects"] = json!([]);
    write_private(&acceptance.receipt_path, &receipt).unwrap();
    assert!(Acceptance::new("local", "hello", directory.path(), "test").is_err());
}
#[test]
fn recording_persists_only_identity_even_when_telemetry_replies() {
    let (_directory, mut acceptance) = setup("local");
    acceptance.test_requests = Some(std::cell::RefCell::new(std::collections::VecDeque::from([
        (
            "POST".into(),
            "/v1/observations".into(),
            json!({"id":"observation-1"}),
        ),
    ])));
    acceptance
        .record(
            "observed",
            Instant::now(),
            json!({"run_id":"run-1","token":"private","output":"transcript"}),
        )
        .unwrap();
    let saved = read_json(&acceptance.receipt_path).unwrap();
    assert_eq!(saved["projects"]["hello"], json!({"run_id":"run-1"}));
    assert_eq!(
        saved["stages"][0]["signals_observation_id"],
        "observation-1"
    );
    assert!(!serde_json::to_string(&saved).unwrap().contains("private"));
    assert_eq!(
        fs::metadata(&acceptance.receipt_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}
#[test]
fn transport_rejects_redirect_without_forwarding_token() {
    let (_directory, acceptance) = setup("local");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0; 4096];
        let count = stream.read(&mut request).unwrap();
        let text = String::from_utf8_lossy(&request[..count]);
        assert!(
            text.to_ascii_lowercase()
                .contains("authorization: bearer secret")
        );
        stream.write_all(b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:9/steal\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
    });
    let result = acceptance.bytes(
        "GET",
        &format!("http://{address}/"),
        None,
        Some("secret"),
        &[],
        2,
    );
    assert!(result.is_err());
    assert!(!result.unwrap_err().to_string().contains("secret"));
    handle.join().unwrap();
}
