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
    assert_ne!(id, operation_id("foundry", &op).unwrap());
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
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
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
                let (mut stream, _) = listener.accept().unwrap();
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
                write!(stream,"HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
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

fn registration() -> Operation {
    Operation {
        key: "project-registration:v1:foundry:deliver".into(),
        kind: "project-registration".into(),
        payload: json!({"schema_version":1,"scope":"foundry","projects":[{"id":"5d80a6aa-0d97-5fbc-b906-18eb04917759","slug":"deliver","name":"Deliver","tenant_id":"foundry","concurrency":1,"isolation":"native","repository_slug":"deliver","runtime":"local"}]}),
    }
}
fn registration_receipt(op: &Operation) -> serde_json::Value {
    let mut project = op.payload["projects"][0].clone();
    project.as_object_mut().unwrap().remove("repository_slug");
    project["repository"] = json!({"id":"12345678-1234-4234-8234-123456789abc","slug":"deliver"});
    project["disposition"] = json!("created");
    json!({"id":operation_id("test",op).unwrap(),"kind":op.kind,"state":"succeeded","result":{"schema_version":1,"scope":"foundry","projects":[project]}})
}
fn registration_supported() {
    let manifest = Manifest {
        installation_id: "test".into(),
        endpoint: "http://127.0.0.1:1".into(),
        token_file: "unused".into(),
        operations: vec![registration()],
    };
    assert!(
        manifest.validate().is_ok(),
        "valid frozen registration payload must be supported"
    );
}
#[test]
fn registration_direct_and_recovered_success_verify_every_tuple() {
    registration_supported();
    let op = registration();
    for recovered in [false, true] {
        for field in [
            "valid",
            "id",
            "slug",
            "name",
            "tenant_id",
            "concurrency",
            "isolation",
            "runtime",
            "repository",
            "disposition",
            "count",
            "unknown",
        ] {
            let mut receipt = registration_receipt(&op);
            match field {
                "valid" => {}
                "count" => receipt["result"]["projects"] = json!([]),
                "repository" => {
                    receipt["result"]["projects"][0][field] = json!({"id":"bad","slug":"deliver"})
                }
                "concurrency" => receipt["result"]["projects"][0][field] = json!(2),
                _ => receipt["result"]["projects"][0][field] = json!("wrong"),
            }
            let mut replies = vec![
                (
                    200,
                    json!({"version":1,"idempotency":true,"operations":["project-registration"]}),
                    false,
                ),
                (404, json!({}), false),
            ];
            if recovered {
                replies.push((500, json!({"error":"private-data"}), false));
            }
            replies.push((200, receipt, false));
            let mut mock = Mock::new(replies);
            mock.manifest.operations = vec![op.clone()];
            let result = Client::new(&mock.manifest).unwrap().apply(&mock.manifest);
            assert_eq!(
                result.is_ok(),
                field == "valid",
                "{field} recovered={recovered}"
            );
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
    }
}
#[test]
fn registration_old_capability_causes_zero_put() {
    registration_supported();
    let mut mock = Mock::new(vec![(200, caps(), false)]);
    mock.manifest.operations = vec![registration()];
    assert!(
        Client::new(&mock.manifest)
            .unwrap()
            .apply(&mock.manifest)
            .is_err()
    );
    assert_eq!(mock.requests.lock().unwrap().len(), 1);
}
#[test]
fn registration_rejects_duplicate_wire_keys_before_value_conversion() {
    let text = serde_json::to_string(&registration()).unwrap().replace(
        "\"runtime\":\"local\"",
        "\"runtime\":\"remote\",\"runtime\":\"local\"",
    );
    assert!(serde_json::from_str::<Operation>(&text).is_err());
}

fn registration_caps() -> serde_json::Value {
    json!({"version":1,"idempotency":true,"operations":["project-registration"]})
}
#[test]
fn registration_confirmed_safe_slug_grammar_roundtrips_authenticated_receipts() {
    for slug in [
        "1deliver", "_deliver", "-deliver", "deliver_", "deliver-", "0", "_", "-",
    ] {
        let mut op = registration();
        op.payload["projects"][0]["slug"] = json!(slug);
        op.payload["projects"][0]["repository_slug"] = json!(slug);
        let parsed = serde_json::from_value::<Operation>(serde_json::to_value(&op).unwrap());
        assert!(parsed.is_ok(), "valid slug {slug}");
        let mut receipt = registration_receipt(&op);
        receipt["result"]["projects"][0]["slug"] = json!(slug);
        receipt["result"]["projects"][0]["repository"]["slug"] = json!(slug);
        let mut mock = Mock::new(vec![
            (200, registration_caps(), false),
            (404, json!({}), false),
            (200, receipt, false),
        ]);
        mock.manifest.operations = vec![op];
        assert!(
            Client::new(&mock.manifest)
                .unwrap()
                .apply(&mock.manifest)
                .is_ok()
        );
    }
}
#[test]
fn registration_typed_payload_bounds_and_unknown_fields() {
    let base = registration();
    for (field, value) in [
        ("id", json!("5D80A6AA-0D97-5FBC-B906-18EB04917759")),
        ("id", json!("not-a-uuid")),
        ("slug", json!("Deliver")),
        ("slug", json!("a".repeat(65))),
        ("slug", json!("../deliver")),
        ("repository_slug", json!("https://token@host/repo")),
        ("repository_slug", json!("a/b")),
        ("name", json!(" \t")),
        ("name", json!("x\u{0085}")),
        ("name", json!("é".repeat(129))),
        ("tenant_id", json!("local")),
        ("runtime", json!("remote")),
        ("isolation", json!("container")),
        ("concurrency", json!(0)),
        ("concurrency", json!(65)),
        ("concurrency", json!(1.0)),
        ("concurrency", json!("1")),
        ("unexpected", json!(true)),
    ] {
        let mut op = base.clone();
        op.payload["projects"][0][field] = value;
        assert!(
            serde_json::from_value::<Operation>(serde_json::to_value(op).unwrap()).is_err(),
            "{field}"
        );
    }
    for field in base.payload["projects"][0].as_object().unwrap().keys() {
        let mut op = base.clone();
        op.payload["projects"][0]
            .as_object_mut()
            .unwrap()
            .remove(field);
        assert!(
            serde_json::from_value::<Operation>(serde_json::to_value(op).unwrap()).is_err(),
            "missing {field}"
        );
    }
    for (field, value) in [
        ("schema_version", json!(1.0)),
        ("schema_version", json!(2)),
        ("scope", json!("local")),
        ("extra", json!(0)),
        ("projects", json!([])),
        (
            "projects",
            json!(vec![base.payload["projects"][0].clone(); 101]),
        ),
    ] {
        let mut op = base.clone();
        op.payload[field] = value;
        assert!(
            serde_json::from_value::<Operation>(serde_json::to_value(op).unwrap()).is_err(),
            "{field}"
        );
    }
    for field in ["id", "slug", "repository_slug"] {
        let mut second = base.payload["projects"][0].clone();
        second["id"] = json!("11111111-1111-4111-8111-111111111111");
        second["slug"] = json!("other");
        second["repository_slug"] = json!("other");
        second[field] = base.payload["projects"][0][field].clone();
        let mut op = base.clone();
        op.payload["projects"].as_array_mut().unwrap().push(second);
        assert!(
            serde_json::from_value::<Operation>(serde_json::to_value(op).unwrap()).is_err(),
            "duplicate {field}"
        );
    }
    for (field, value) in [
        ("name", json!("é".repeat(128))),
        ("concurrency", json!(64)),
        ("isolation", json!("vm")),
    ] {
        let mut op = base.clone();
        op.payload["projects"][0][field] = value;
        assert!(
            serde_json::from_value::<Operation>(serde_json::to_value(op).unwrap()).is_ok(),
            "valid {field}"
        );
    }
}
#[test]
fn registration_duplicate_and_unknown_success_fields_are_rejected_direct_and_recovered() {
    for recovered in [false, true] {
        for field in [
            "schema_version",
            "scope",
            "projects",
            "repository",
            "runtime",
        ] {
            let valid = registration_receipt(&registration()).to_string();
            let key = format!("\"{field}\":");
            let duplicate = valid.replacen(&key, &format!("\"{field}\":null,{key}"), 1);
            let mut replies = vec![(200, registration_caps(), false), (404, json!({}), false)];
            if recovered {
                replies.push((500, json!({}), false));
            }
            replies.push((200, json!(duplicate), false));
            let mut mock = Mock::new(replies);
            mock.manifest.operations = vec![registration()];
            assert!(
                Client::new(&mock.manifest)
                    .unwrap()
                    .apply(&mock.manifest)
                    .is_err()
            );
        }
    }
}
#[test]
fn registration_uncertainty_and_terminal_states_block_dependent_writes() {
    for state in ["running", "failed", "superseded", "absent", "succeeded"] {
        let mut result = registration_receipt(&registration());
        result["state"] = json!(state);
        let status = if state == "absent" { 404 } else { 200 };
        if state == "succeeded" {
            result["result"]["scope"] = json!("local");
        }
        let mut mock = Mock::new(vec![
            (200, registration_caps(), false),
            (404, json!({}), false),
            (500, json!({"error":"sensitive /path token"}), false),
            (status, result, false),
        ]);
        mock.manifest.operations = vec![
            registration(),
            Operation {
                key: "next".into(),
                ..registration()
            },
        ];
        let error = Client::new(&mock.manifest)
            .unwrap()
            .apply(&mock.manifest)
            .err()
            .unwrap()
            .to_string();
        assert!(!error.contains("sensitive"));
        let requests = mock.requests.lock().unwrap();
        assert_eq!(requests.len(), 4);
        assert_eq!(requests.iter().filter(|r| r.starts_with("PUT")).count(), 1);
        assert_eq!(requests[1].lines().next(), requests[3].lines().next());
    }
}
#[test]
fn registration_known_repository_identity_cannot_change_but_first_uuid_is_server_owned() {
    let mut first = registration_receipt(&registration());
    first["result"]["projects"][0]["repository"]["id"] =
        json!("22222222-2222-4222-8222-222222222222");
    let second = registration_receipt(&registration());
    let mut mock = Mock::new(vec![
        (200, registration_caps(), false),
        (200, first, false),
        (200, registration_caps(), false),
        (200, second, false),
    ]);
    mock.manifest.operations = vec![registration()];
    let client = Client::new(&mock.manifest).unwrap();
    assert!(client.status(&mock.manifest).is_ok());
    assert!(client.status(&mock.manifest).is_err());
    assert!(
        mock.requests
            .lock()
            .unwrap()
            .iter()
            .all(|r| r.starts_with("GET"))
    );
}
#[test]
fn registration_repository_uniqueness_order_and_reconciled_disposition() {
    let mut op = registration();
    let mut second = op.payload["projects"][0].clone();
    second["id"] = json!("11111111-1111-4111-8111-111111111111");
    second["slug"] = json!("other");
    second["repository_slug"] = json!("other");
    op.payload["projects"]
        .as_array_mut()
        .unwrap()
        .push(second.clone());
    for mode in ["valid", "duplicate-repository", "reverse"] {
        let mut receipt = registration_receipt(&op);
        second.as_object_mut().unwrap().remove("repository_slug");
        second["repository"] = json!({"slug":"other","id":if mode=="duplicate-repository" {"12345678-1234-4234-8234-123456789abc"} else {"33333333-3333-4333-8333-333333333333"}});
        second["disposition"] = json!("reconciled");
        receipt["result"]["projects"]
            .as_array_mut()
            .unwrap()
            .push(second.clone());
        if mode == "reverse" {
            receipt["result"]["projects"]
                .as_array_mut()
                .unwrap()
                .reverse();
        }
        let mut mock = Mock::new(vec![
            (200, registration_caps(), false),
            (200, receipt, false),
        ]);
        mock.manifest.operations = vec![op.clone()];
        assert_eq!(
            Client::new(&mock.manifest)
                .unwrap()
                .status(&mock.manifest)
                .is_ok(),
            mode == "valid"
        );
    }
}
#[test]
fn other_kind_duplicate_payload_behavior_and_hash_stay_compatible() {
    let op:Operation=serde_json::from_str(r#"{"key":"pool","kind":"account-pool","payload":{"secret":"old","secret":"private-payload"}}"#).unwrap();
    assert_eq!(op.payload, json!({"secret":"private-payload"}));
    assert_eq!(
        operation_id("test", &op).unwrap(),
        receipt("succeeded")["id"]
    );
}
