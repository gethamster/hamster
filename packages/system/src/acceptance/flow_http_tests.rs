use super::*;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    thread::JoinHandle,
};

struct Reply {
    method: &'static str,
    path: String,
    status: u16,
    body: String,
    scope: Option<(String, String)>,
    payload: Option<Value>,
}
impl Reply {
    fn json(method: &'static str, path: &str, body: Value) -> Self {
        Self {
            method,
            path: path.into(),
            status: 200,
            body: body.to_string(),
            scope: None,
            payload: None,
        }
    }
    fn observation() -> Self {
        Self::json(
            "POST",
            "/v1/observations",
            json!({"id":"fixture-observation"}),
        )
    }
    fn scoped(mut self, driver: &Acceptance) -> Self {
        self.scope = Some((driver.scope.clone(), driver.project_id.clone()));
        self
    }
}
struct Servers {
    base: u16,
    listeners: Vec<Option<TcpListener>>,
    workers: Vec<JoinHandle<()>>,
}
impl Servers {
    fn new() -> Self {
        for _ in 0..100 {
            let first = TcpListener::bind("127.0.0.1:0").unwrap();
            let base = first.local_addr().unwrap().port();
            if base > u16::MAX - 4 {
                continue;
            }
            let mut listeners = vec![Some(first)];
            for offset in 1..5 {
                match TcpListener::bind(("127.0.0.1", base + offset)) {
                    Ok(listener) => listeners.push(Some(listener)),
                    Err(_) => break,
                }
            }
            if listeners.len() == 5 {
                return Self {
                    base,
                    listeners,
                    workers: vec![],
                };
            }
        }
        panic!("could not reserve fixture ports");
    }
    fn serve(&mut self, offset: usize, replies: Vec<Reply>) {
        let listener = self.listeners[offset].take().unwrap();
        listener.set_nonblocking(true).unwrap();
        self.workers.push(std::thread::spawn(move || {
            for reply in replies {
                let deadline = Instant::now() + Duration::from_secs(10);
                let mut stream = loop {
                    match listener.accept() {
                        Ok((stream, _)) => break stream,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            assert!(
                                Instant::now() < deadline,
                                "fixture request missing: {}",
                                reply.path
                            );
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(error) => panic!("fixture accept failed: {error}"),
                    }
                };
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                reader.read_line(&mut first).unwrap();
                assert_eq!(
                    first.trim(),
                    format!("{} {} HTTP/1.1", reply.method, reply.path)
                );
                let mut headers = BTreeMap::new();
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" {
                        break;
                    }
                    let (name, value) = line.split_once(':').unwrap();
                    headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
                }
                assert!(
                    headers
                        .get("authorization")
                        .is_some_and(|value| value.starts_with("Bearer "))
                );
                if let Some((tenant, project)) = reply.scope {
                    assert_eq!(headers.get("x-adam-tenant"), Some(&tenant));
                    assert_eq!(headers.get("x-adam-project"), Some(&project));
                }
                let length = headers
                    .get("content-length")
                    .map(|value| value.parse::<usize>().unwrap())
                    .unwrap_or(0);
                assert!(length <= 16_384);
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                if let Some(payload) = reply.payload {
                    assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), payload);
                }
                write!(
                    stream,
                    "HTTP/1.1 {} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    reply.status,
                    reply.body.len(),
                    reply.body
                )
                .unwrap();
            }
        }));
    }
    fn finish(self) {
        for worker in self.workers {
            worker.join().unwrap();
        }
    }
}
fn stream_path(session: &str) -> String {
    format!("/eve/v1/session/{session}/stream?startIndex=0&includeTailIndex=1")
}
fn submitted_events() -> String {
    format!(
        "{}\n{}\n",
        json!({"type":"action.result","data":{"status":"completed","result":{"toolName":"submit_run","output":{"run_id":"run-1","branch_ref":"refs/heads/run-1"}}}}),
        json!({"type":"turn.completed"})
    )
}
fn stream_reply(driver: &Acceptance, body: String) -> Reply {
    let mut reply = Reply::json("GET", &stream_path("fixture-session"), Value::Null).scoped(driver);
    reply.body = body;
    reply
}
fn cli_args(directory: &Path, scope: &str, stage: &str) -> Vec<String> {
    vec![
        scope.into(),
        stage.into(),
        "--state-dir".into(),
        directory.display().to_string(),
        "--key".into(),
        "test".into(),
        "--project".into(),
        if scope == "local" { "hello" } else { "system" }.into(),
        "--wait-seconds".into(),
        "0".into(),
    ]
}
fn execute_cli(args: &[String], base: u16) -> Result<Value> {
    run_with(args, |scope, project, state, key, scenario| {
        let mut driver = Acceptance::new_with_scenario(scope, project, state, key, scenario)?;
        driver.base = base;
        Ok(driver)
    })
}

#[test]
fn initial_chat_and_cli_continuation_use_real_scoped_transport_and_one_session() {
    let (dir, driver) = setup("local");
    let mut servers = Servers::new();
    let mut creation = Reply::json(
        "POST",
        "/eve/v1/session",
        json!({"sessionId":"fixture-session"}),
    )
    .scoped(&driver);
    creation.payload = Some(
        json!({"message":format!("Invoke submit_run exactly once with {}. Use this selected project and its existing source repository. Reuse this same idempotency_key to reconcile an uncertain response; keep the durable Run branch.", json!({"objective":OBJECTIVES[0],"idempotency_key":"test-hello"}))}),
    );
    servers.serve(
        0,
        vec![
            creation,
            stream_reply(&driver, submitted_events()),
            stream_reply(&driver, submitted_events()),
        ],
    );
    servers.serve(
        4,
        vec![
            Reply::observation(),
            Reply::observation(),
            Reply::observation(),
        ],
    );
    let args = cli_args(dir.path(), "local", "agent");
    assert_eq!(
        execute_cli(&args, servers.base).unwrap()["end_to_end_verified"],
        false
    );
    let saved = read_json(&dir.path().join("acceptance/test.json")).unwrap();
    assert_eq!(saved["projects"]["hello"]["session_id"], "fixture-session");
    assert_eq!(saved["projects"]["hello"]["run_id"], "run-1");
    execute_cli(&args, servers.base).unwrap();
    let continued = read_json(&dir.path().join("acceptance/test.json")).unwrap();
    assert_eq!(
        continued["stages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|stage| stage["stage"] == "discover_agent_requested")
            .count(),
        1
    );
    servers.finish();
}

#[test]
fn pending_and_failed_streams_keep_original_session_and_cannot_claim_submission() {
    for (body, pending, expected_error) in [
        ("".to_owned(), true, ""),
        (
            "not-json\n".to_owned(),
            false,
            "invalid Discovery stream event",
        ),
        (
            format!("{}\n", json!({"type":"turn.failed"})),
            false,
            "Discovery agent turn failed",
        ),
        (
            format!("{}\n", json!({"type":"turn.completed"})),
            false,
            "without confirmed submit_run",
        ),
    ] {
        let (dir, mut driver) = setup("local");
        driver.receipt["projects"]["hello"]["session_id"] = json!("fixture-session");
        driver.save().unwrap();
        let mut servers = Servers::new();
        servers.serve(0, vec![stream_reply(&driver, body)]);
        servers.serve(4, vec![Reply::observation()]);
        let result = execute_cli(&cli_args(dir.path(), "local", "agent"), servers.base);
        if pending {
            assert_eq!(result.unwrap()["pending"], true);
        } else {
            assert!(result.unwrap_err().to_string().contains(expected_error));
        }
        let saved = read_json(&driver.receipt_path).unwrap();
        assert_eq!(saved["projects"]["hello"]["session_id"], "fixture-session");
        assert!(
            !saved["stages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|stage| stage["stage"] == "discover_agent_submitted")
        );
        assert_eq!(saved["end_to_end_verified"], false);
        servers.finish();
    }
}

#[test]
fn malformed_session_response_or_revoked_auth_never_starts_observation_stream() {
    for (status, body, expected) in [
        (
            200,
            json!({"sessionId":"../unsafe"}),
            "safe session identity",
        ),
        (200, json!({}), "sessionId"),
        (
            401,
            json!({"error":"private upstream detail"}),
            "status 401",
        ),
    ] {
        let (dir, driver) = setup("local");
        let mut servers = Servers::new();
        let mut create = Reply::json("POST", "/eve/v1/session", body).scoped(&driver);
        create.status = status;
        servers.serve(0, vec![create]);
        servers.serve(4, vec![Reply::observation()]);
        let error = execute_cli(&cli_args(dir.path(), "local", "agent"), servers.base)
            .unwrap_err()
            .to_string();
        assert!(error.contains(expected));
        assert!(!error.contains("private upstream detail"));
        let saved = read_json(&driver.receipt_path).unwrap();
        assert!(saved["projects"]["hello"]["session_id"].is_null());
        servers.finish();
    }
}

#[test]
fn cli_status_and_pending_worker_observe_scoped_run_without_resubmission() {
    let (dir, driver) = setup("local");
    let credentials = dir.path().join("credentials.json");
    let mut tokens = read_json(&credentials).unwrap();
    tokens["bridge"]["hello"] = json!("fixture-bridge-token-123456789");
    write_private(&credentials, &tokens).unwrap();
    driver.save().unwrap();
    let mut servers = Servers::new();
    servers.serve(
        1,
        vec![Reply::json(
            "GET",
            &format!(
                "/adam/v1/runs/run-1?tenant_id=local&project_id={}",
                driver.project_id
            ),
            run_state(&driver),
        )],
    );
    let mut summary = Reply::json(
        "POST",
        &format!("/v1/projects/{}/operations/summary", driver.project_id),
        json!({"status":"running"}),
    );
    summary.payload = Some(json!({"task":"run-1"}));
    servers.serve(2, vec![summary]);
    servers.serve(4, vec![Reply::observation(), Reply::observation()]);
    assert_eq!(
        execute_cli(&cli_args(dir.path(), "local", "status"), servers.base).unwrap()["end_to_end_verified"],
        false
    );
    assert_eq!(
        execute_cli(&cli_args(dir.path(), "local", "wait"), servers.base).unwrap()["pending"],
        true
    );
    let saved = read_json(&driver.receipt_path).unwrap();
    assert_eq!(saved["projects"]["hello"]["run_id"], "run-1");
    assert_eq!(saved["stages"][0]["stage"], "observed");
    assert_eq!(saved["stages"][1]["stage"], "wait_pending");
    servers.finish();
}

#[test]
fn cli_rejects_work_driving_browser_commands_before_constructing_driver() {
    let (dir, _) = setup("local");
    for stage in [
        "submit",
        "seed",
        "workspace",
        "agent",
        "integrate",
        "checkpoint",
        "publish",
        "promote",
        "recover",
        "continue-feedback",
    ] {
        let mut args = cli_args(dir.path(), "local", stage);
        args.extend([
            "--scenario".into(),
            super::super::super::browser_v2::SCENARIO.into(),
        ]);
        assert!(
            run_with(&args, |_, _, _, _, _| panic!(
                "browser mutation constructed a driver"
            ))
            .is_err(),
            "{stage}"
        );
    }
    for extra in [
        vec!["--unknown", "value"],
        vec!["--key", "duplicate"],
        vec!["--scenario"],
    ] {
        let mut args = cli_args(dir.path(), "local", "status");
        args.extend(extra.into_iter().map(str::to_owned));
        assert!(
            run_with(&args, |_, _, _, _, _| panic!(
                "invalid command constructed a driver"
            ))
            .is_err()
        );
    }
    for duration in ["invalid", "3601"] {
        let mut args = cli_args(dir.path(), "local", "status");
        *args.last_mut().unwrap() = duration.into();
        assert!(execute_cli(&args, Servers::new().base).is_err());
    }
    assert!(!dir.path().join("acceptance/test.json").exists());
}

#[test]
fn cli_studio_default_and_missing_browser_attachment_hold_without_model_dispatch() {
    for browser in [false, true] {
        let scope = if browser { "local" } else { "standalone" };
        let (dir, _) = setup(scope);
        let mut servers = Servers::new();
        servers.serve(4, vec![Reply::observation()]);
        let mut args = cli_args(dir.path(), scope, if browser { "attach" } else { "agent" });
        if browser {
            args.extend([
                "--scenario".into(),
                super::super::super::browser_v2::SCENARIO.into(),
            ]);
        } else {
            args.drain(6..8);
        }
        let error = execute_cli(&args, servers.base).unwrap_err().to_string();
        assert!(
            error.contains(if browser {
                "--session-id"
            } else {
                "--allow-model"
            }),
            "{error}"
        );
        let receipt = read_json(&dir.path().join("acceptance/test.json")).unwrap();
        assert_eq!(receipt["end_to_end_verified"], false);
        assert_eq!(
            receipt["stages"][0]["stage"],
            if browser {
                "attach_failed"
            } else {
                "agent_failed"
            }
        );
        servers.finish();
    }
}
