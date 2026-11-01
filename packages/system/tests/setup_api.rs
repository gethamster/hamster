use serde_json::json;
use system_setup::{Manifest, Operation, operation_id, validate_endpoint};

#[test]
fn endpoint_rejects_insecure_remote_and_url_credentials() {
    for value in [
        "http://example.com",
        "https://user:pass@example.com",
        "https://example.com?a=b",
        "https://example.com/#x",
        "file:///tmp/api",
    ] {
        assert!(validate_endpoint(value).is_err(), "accepted {value}");
    }
    for value in [
        "http://127.0.0.1:1234",
        "http://[::1]:1234",
        "https://delivery.example.com",
    ] {
        assert!(validate_endpoint(value).is_ok(), "rejected {value}");
    }
}

#[test]
fn identity_includes_installation_key_and_payload_without_disclosing_them() {
    let op = Operation {
        key: "account".into(),
        kind: "account-pool".into(),
        payload: json!({"secret": "private-token"}),
    };
    let id = operation_id("local", &op).unwrap();
    assert_eq!(id, operation_id("local", &op).unwrap());
    assert_ne!(id, operation_id("standalone", &op).unwrap());
    assert!(!id.contains("private-token"));
}

#[test]
fn manifest_rejects_duplicate_operation_keys() {
    let manifest: Manifest = serde_json::from_value(json!({
        "installation_id":"local", "endpoint":"http://127.0.0.1:9000", "token_file":"admin.token",
        "operations":[{"key":"same", "kind":"account-pool", "payload":{}}, {"key":"same", "kind":"account-pool", "payload":{}}]
    })).unwrap();
    assert!(manifest.validate().is_err());
}

use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::{Arc, Mutex},
    time::Duration,
};
use system_setup::Client;
struct Mock {
    manifest: Manifest,
    requests: Arc<Mutex<Vec<String>>>,
    handle: Option<std::thread::JoinHandle<()>>,
}
impl Mock {
    fn new(replies: Vec<(u16, serde_json::Value, bool)>) -> Self {
        Self::delayed(replies, Duration::ZERO)
    }
    fn delayed(replies: Vec<(u16, serde_json::Value, bool)>, delay: Duration) -> Self {
        Self::responses(replies, delay, false)
    }
    fn responses(
        replies: Vec<(u16, serde_json::Value, bool)>,
        delay: Duration,
        truncate_put: bool,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        // Bound missing-request regressions instead of hanging during Drop.
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let token_file = std::env::temp_dir().join(format!(
            "system-test-{}-{}.token",
            std::process::id(),
            listener.local_addr().unwrap().port()
        ));
        std::fs::write(&token_file, "secret-admin-token").unwrap();
        let manifest = Manifest {
            installation_id: "test".into(),
            endpoint,
            token_file,
            operations: vec![Operation {
                key: "pool".into(),
                kind: "account-pool".into(),
                payload: json!({"secret":"private-payload"}),
            }],
        };
        let requests = Arc::new(Mutex::new(vec![]));
        let captured = requests.clone();
        let handle = std::thread::spawn(move || {
            for (status, body, disconnect) in replies {
                let deadline = std::time::Instant::now() + Duration::from_secs(2);
                let (mut stream, _) = loop {
                    match listener.accept() {
                        Ok(connection) => break connection,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            if std::time::Instant::now() >= deadline {
                                return;
                            }
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(error) => panic!("mock accept failed: {error}"),
                    }
                };
                // Accepted sockets inherit nonblocking mode on macOS; restore
                // blocking reads so the existing timeout waits for request bytes.
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut request = Vec::new();
                let mut buf = [0; 4096];
                loop {
                    let count = stream.read(&mut buf).unwrap();
                    if count == 0 {
                        break;
                    }
                    request.extend_from_slice(&buf[..count]);
                    if let Some(end) = request.windows(4).position(|s| s == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&request[..end]);
                        let len = headers
                            .lines()
                            .find_map(|line| {
                                line.to_ascii_lowercase()
                                    .strip_prefix("content-length: ")
                                    .and_then(|v| v.parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if request.len() >= end + 4 + len {
                            break;
                        }
                    }
                }
                let truncated = truncate_put && request.starts_with(b"PUT ");
                captured
                    .lock()
                    .unwrap()
                    .push(String::from_utf8(request).unwrap());
                if disconnect {
                    std::thread::sleep(delay);
                    continue;
                }
                let body = body
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| body.to_string());
                let length = body.len() + usize::from(truncated);
                write!(stream,"HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}").unwrap();
                if truncated {
                    stream.flush().unwrap();
                    std::thread::sleep(delay);
                }
            }
        });
        Self {
            manifest,
            requests,
            handle: Some(handle),
        }
    }
}
impl Drop for Mock {
    fn drop(&mut self) {
        std::fs::remove_file(&self.manifest.token_file).unwrap();
        if let Some(handle) = self.handle.take() {
            handle.join().unwrap();
        }
    }
}
fn caps() -> serde_json::Value {
    json!({"version":1,"operations":["account-pool"],"idempotency":true})
}
fn receipt(state: &str) -> serde_json::Value {
    let op = Operation {
        key: "pool".into(),
        kind: "account-pool".into(),
        payload: json!({"secret":"private-payload"}),
    };
    json!({"id":operation_id("test",&op).unwrap(),"kind":"account-pool","state":state,"result":{"secret":"must-not-print"}})
}
#[test]
fn applies_authenticated_operation_and_redacts_reports() {
    let mock = Mock::new(vec![
        (200, caps(), false),
        (404, json!({}), false),
        (200, receipt("succeeded"), false),
    ]);
    let result = Client::new(&mock.manifest)
        .unwrap()
        .apply(&mock.manifest)
        .unwrap();
    let output = serde_json::to_string(&result).unwrap();
    assert!(!output.contains("secret"));
    let requests = mock.requests.lock().unwrap();
    assert!(
        requests
            .iter()
            .all(|r| r.contains("authorization: Bearer secret-admin-token"))
    );
    assert!(requests[2].starts_with("PUT /v1/setup/operations/"));
    assert!(requests[2].contains("\"config\""));
}
#[test]
fn incompatible_capability_prevents_writes() {
    let mock = Mock::new(vec![(
        200,
        json!({"version":2,"operations":["account-pool"],"idempotency":true}),
        false,
    )]);
    assert!(
        Client::new(&mock.manifest)
            .unwrap()
            .apply(&mock.manifest)
            .is_err()
    );
    assert_eq!(mock.requests.lock().unwrap().len(), 1);
}
#[test]
fn successful_receipt_is_not_replayed() {
    let mock = Mock::new(vec![
        (200, caps(), false),
        (200, receipt("succeeded"), false),
    ]);
    assert!(
        Client::new(&mock.manifest)
            .unwrap()
            .apply(&mock.manifest)
            .is_ok()
    );
    assert!(
        mock.requests
            .lock()
            .unwrap()
            .iter()
            .all(|r| r.starts_with("GET"))
    );
}
#[test]
fn uncertain_write_is_reconciled_without_replay() {
    let mock = Mock::new(vec![
        (200, caps(), false),
        (404, json!({}), false),
        (200, json!({}), true),
        (200, receipt("running"), false),
    ]);
    let error = Client::new(&mock.manifest)
        .unwrap()
        .apply(&mock.manifest)
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("running"));
    assert!(!error.contains("private-payload"));
    assert_eq!(
        mock.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.starts_with("PUT"))
            .count(),
        1
    );
}
#[test]
fn unauthorized_response_is_redacted() {
    let mock = Mock::new(vec![(
        401,
        json!({"error":"private-payload secret-admin-token"}),
        false,
    )]);
    let error = Client::new(&mock.manifest)
        .unwrap()
        .apply(&mock.manifest)
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("401"));
    assert!(!error.contains("private-payload"));
    assert!(!error.contains("secret-admin-token"));
}
#[test]
fn conflicting_request_is_never_accepted_as_success() {
    let mock = Mock::new(vec![
        (200, caps(), false),
        (404, json!({}), false),
        (409, json!({"error":"private-payload"}), false),
    ]);
    let error = Client::new(&mock.manifest)
        .unwrap()
        .apply(&mock.manifest)
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("409"));
    assert!(!error.contains("private-payload"));
    assert_eq!(mock.requests.lock().unwrap().len(), 3);
}
#[test]
fn redirect_is_not_followed() {
    let mock = Mock::new(vec![(302, json!({"location":"http://example.com"}), false)]);
    assert!(
        Client::new(&mock.manifest)
            .unwrap()
            .apply(&mock.manifest)
            .is_err()
    );
    assert_eq!(mock.requests.lock().unwrap().len(), 1);
}

#[test]
fn actual_write_timeout_reconciles_durable_success() {
    let mock = Mock::delayed(
        vec![
            (200, caps(), false),
            (404, json!({}), false),
            (200, json!({}), true),
            (200, receipt("succeeded"), false),
        ],
        Duration::from_millis(150),
    );
    let client = Client::with_timeout(&mock.manifest, Duration::from_millis(100)).unwrap();
    assert!(client.apply(&mock.manifest).is_ok());
    assert_eq!(
        mock.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.starts_with("PUT"))
            .count(),
        1
    );
}

#[test]
fn superseded_operation_is_visible_but_never_replayed() {
    let mock = Mock::new(vec![
        (200, caps(), false),
        (200, receipt("superseded"), false),
    ]);
    let reports = Client::new(&mock.manifest)
        .unwrap()
        .status(&mock.manifest)
        .unwrap();
    assert_eq!(reports[0].state, "superseded");
}
#[test]
fn status_reports_absent_without_mutation() {
    let mock = Mock::new(vec![(200, caps(), false), (404, json!({}), false)]);
    assert_eq!(
        Client::new(&mock.manifest)
            .unwrap()
            .status(&mock.manifest)
            .unwrap()[0]
            .state,
        "absent"
    );
    assert!(
        mock.requests
            .lock()
            .unwrap()
            .iter()
            .all(|r| r.starts_with("GET"))
    );
}
#[test]
fn mismatched_receipt_is_rejected() {
    let mock = Mock::new(vec![
        (200, caps(), false),
        (
            200,
            json!({"id":"wrong","kind":"account-pool","state":"succeeded"}),
            false,
        ),
    ]);
    assert!(
        Client::new(&mock.manifest)
            .unwrap()
            .apply(&mock.manifest)
            .is_err()
    );
}
#[test]
fn plan_needs_no_token_and_discloses_no_payload() {
    let manifest = Manifest {
        installation_id: "test".into(),
        endpoint: "https://example.com".into(),
        token_file: "/missing".into(),
        operations: vec![Operation {
            key: "pool".into(),
            kind: "account-pool".into(),
            payload: json!({"secret":"hide-me"}),
        }],
    };
    let output = serde_json::to_string(&system_setup::plan(&manifest).unwrap()).unwrap();
    assert!(!output.contains("hide-me"));
    assert!(output.contains("planned"));
}

#[test]
fn cli_apply_resolves_relative_token_and_redacts_output() {
    let mock = Mock::new(vec![
        (200, caps(), false),
        (404, json!({}), false),
        (200, receipt("succeeded"), false),
    ]);
    let path = mock.manifest.token_file.with_extension("json");
    let mut manifest = mock.manifest.clone();
    manifest.token_file = manifest.token_file.file_name().unwrap().into();
    std::fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_system"))
        .args(["setup", "apply"])
        .arg(&path)
        .output()
        .unwrap();
    std::fs::remove_file(path).unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("succeeded"));
    assert!(!text.contains("secret"));
    assert!(!text.contains("private-payload"));
}
#[test]
fn cli_help_and_invalid_inputs_do_not_echo_secrets() {
    let binary = env!("CARGO_BIN_EXE_system");
    let output = std::process::Command::new(binary)
        .arg("--help")
        .output()
        .unwrap();
    assert!(output.status.success());
    let help = String::from_utf8_lossy(&output.stdout);
    assert!(help.contains("system local"));
    assert!(help.contains("system setup git"));
    for args in [
        vec!["private-secret"],
        vec!["setup", "apply", "/missing"],
        vec!["setup", "local-plan"],
        vec!["setup", "plan", "path", "extra"],
        vec!["local", "up"],
        vec!["local", "up", "local", "/missing", "private-secret"],
        vec!["setup", "git", "local"],
    ] {
        let output = std::process::Command::new(binary)
            .args(args)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(!String::from_utf8_lossy(&output.stderr).contains("private-secret"));
    }
}
#[test]
fn cli_plan_and_status_use_same_ids() {
    let mock = Mock::new(vec![
        (200, caps(), false),
        (200, receipt("succeeded"), false),
    ]);
    let path = mock.manifest.token_file.with_extension("json");
    std::fs::write(&path, serde_json::to_vec(&mock.manifest).unwrap()).unwrap();
    for action in ["plan", "status"] {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_system"))
            .args(["setup", action])
            .arg(&path)
            .output()
            .unwrap();
        assert!(output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stdout)
                .contains(&operation_id("test", &mock.manifest.operations[0]).unwrap())
        );
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn superseded_apply_requires_explicit_new_intent() {
    let mock = Mock::new(vec![
        (200, caps(), false),
        (200, receipt("superseded"), false),
    ]);
    let error = Client::new(&mock.manifest)
        .unwrap()
        .apply(&mock.manifest)
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("new manifest operation key"));
    assert!(
        mock.requests
            .lock()
            .unwrap()
            .iter()
            .all(|r| r.starts_with("GET"))
    );
}

#[path = "setup_api/registration.rs"]
mod registration;
