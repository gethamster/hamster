use super::*;
use std::sync::Mutex;

struct Fixture {
    calls: Mutex<Vec<(Method, String)>>,
    checks: Value,
    policy: Value,
    fail_cleanup: bool,
}
impl Fixture {
    fn good() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            checks: CHECKS
                .iter()
                .map(|key| (key.to_string(), Value::Bool(true)))
                .collect(),
            policy: fixture_policy(),
            fail_cleanup: false,
        }
    }
}
impl Backend for Fixture {
    fn request(
        &self,
        method: Method,
        url: &str,
        token: &str,
        _payload: Option<&Value>,
    ) -> Result<Value> {
        assert_eq!(token, "private-not-for-logs");
        self.calls
            .lock()
            .unwrap()
            .push((method.clone(), url.into()));
        if method == Method::DELETE && self.fail_cleanup {
            anyhow::bail!("cleanup rejected");
        }
        Ok(if method == Method::GET {
            self.policy.clone()
        } else {
            Value::Null
        })
    }
    fn harness(&self, remote: &str, _source: &Path, token: &str) -> Result<Value> {
        assert!(remote.contains("/local/git-acceptance-"));
        assert!(!remote.contains(token));
        assert_eq!(token, "private-not-for-logs");
        Ok(self.checks.clone())
    }
    fn source_identity(&self, _source: &Path) -> Result<String> {
        Ok("a".repeat(40))
    }
}
fn state() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("credentials.json"),
        r#"{"scope":"local","git_operator":"private-not-for-logs"}"#,
    )
    .unwrap();
    dir
}

#[test]
fn fixture_is_operator_only_and_force_push_is_prohibited() {
    let policy = fixture_policy();
    assert_eq!(
        policy["rules"][0]["effect"]["protect"]["bypass"],
        json!(["operator"])
    );
    assert_eq!(policy["rules"][1]["effect"]["protect"]["bypass"], json!([]));
    assert_eq!(
        policy["rules"][1]["effect"]["protect"]["restricts"],
        json!(["force-push"])
    );
}

#[test]
fn successful_probe_verifies_policy_cleans_up_and_never_exports_token() {
    let dir = state();
    let receipt = dir.path().join("receipt.json");
    let fixture = Fixture::good();
    let result = run_with("local", dir.path(), dir.path(), &receipt, &fixture).unwrap();
    assert_eq!(result["fixture_removed"], true);
    assert!(
        !std::fs::read_to_string(&receipt)
            .unwrap()
            .contains("private-not-for-logs")
    );
    let calls = fixture.calls.lock().unwrap();
    assert_eq!(
        calls
            .iter()
            .map(|(method, _)| method.clone())
            .collect::<Vec<_>>(),
        vec![Method::PUT, Method::PUT, Method::GET, Method::DELETE]
    );
}

#[test]
fn missing_or_failed_checks_never_write_a_passing_receipt() {
    for failed in CHECKS {
        let dir = state();
        let receipt = dir.path().join("receipt.json");
        let mut fixture = Fixture::good();
        fixture.checks[failed] = Value::Bool(false);
        assert!(
            run_with("local", dir.path(), dir.path(), &receipt, &fixture)
                .unwrap_err()
                .to_string()
                .contains("did not pass")
        );
        assert!(!receipt.exists());
        assert_eq!(
            fixture.calls.lock().unwrap().last().unwrap().0,
            Method::DELETE
        );
    }
    let dir = state();
    let fixture = Fixture {
        checks: json!({"atomic_success":true}),
        ..Fixture::good()
    };
    assert!(
        run_with(
            "local",
            dir.path(),
            dir.path(),
            &dir.path().join("receipt.json"),
            &fixture
        )
        .is_err()
    );
}

#[test]
fn altered_policy_and_failed_cleanup_cannot_succeed() {
    for cleanup in [false, true] {
        let dir = state();
        let receipt = dir.path().join("receipt.json");
        let mut fixture = Fixture::good();
        if cleanup {
            fixture.fail_cleanup = true;
        } else {
            fixture.policy["rules"][1]["effect"]["protect"]["bypass"] = json!(["operator"]);
        }
        assert!(run_with("local", dir.path(), dir.path(), &receipt, &fixture).is_err());
        assert!(!receipt.exists());
        assert_eq!(
            fixture.calls.lock().unwrap().last().unwrap().0,
            Method::DELETE
        );
    }
}

#[test]
fn existing_receipt_and_wrong_scope_fail_before_network_calls() {
    let dir = state();
    let receipt = dir.path().join("receipt.json");
    let fixture = Fixture::good();
    assert!(run_with("standalone", dir.path(), dir.path(), &receipt, &fixture).is_err());
    std::fs::write(&receipt, "existing").unwrap();
    assert!(run_with("local", dir.path(), dir.path(), &receipt, &fixture).is_err());
    assert!(fixture.calls.lock().unwrap().is_empty());
}

#[test]
fn harness_token_is_only_in_child_environment() {
    let command = harness_command(
        Path::new("/tmp/source"),
        Path::new("/tmp/Cargo.toml"),
        "http://127.0.0.1/fixture.git",
        "private-not-for-logs",
        true,
    );
    assert!(
        !format!("{:?}", command.get_args().collect::<Vec<_>>()).contains("private-not-for-logs")
    );
    assert!(
        command
            .get_envs()
            .any(|(key, value)| key == "GIT_ACCEPTANCE_TOKEN"
                && value == Some(std::ffi::OsStr::new("private-not-for-logs")))
    );
}

#[test]
fn policy_normalization_only_removes_documented_defaults() {
    let value =
        json!({"a":null,"principals":[],"paths":[],"unknown":[],"nested":[{"paths":["x"]}]});
    assert_eq!(
        normalize_policy(value),
        json!({"unknown":[],"nested":[{"paths":["x"]}]})
    );
}

fn native_reply(status: u16, body: String) -> (Native, String, std::thread::JoinHandle<String>) {
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut headers = String::new();
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if line == "\r\n" {
                break;
            }
            headers.push_str(&line);
        }
        let _ = write!(
            stream,
            "HTTP/1.1 {status} Reply\r\nLocation: /must-not-follow\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        headers
    });
    let native = Native {
        client: Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap(),
    };
    (native, endpoint, handle)
}

#[test]
fn native_git_api_bounds_body_authenticates_and_rejects_redirects() {
    let (native, url, server) = native_reply(200, r#"{"version":1}"#.into());
    assert_eq!(
        native
            .request(Method::GET, &url, "fixture-private", None)
            .unwrap()["version"],
        1
    );
    assert!(
        server
            .join()
            .unwrap()
            .contains("authorization: Bearer fixture-private")
    );
    for (status, body) in [
        (302, String::new()),
        (500, String::new()),
        (200, "invalid JSON".into()),
        (200, "x".repeat(1024 * 1024 + 1)),
    ] {
        let (native, url, server) = native_reply(status, body);
        assert!(
            native
                .request(Method::GET, &url, "fixture-private", None)
                .is_err()
        );
        server.join().unwrap();
    }
    let (native, url, server) = native_reply(204, String::new());
    assert!(
        native
            .request(Method::PUT, &url, "fixture-private", Some(&json!({})))
            .unwrap()
            .is_null()
    );
    server.join().unwrap();
}

#[test]
fn native_source_identity_uses_actual_commit_and_missing_source_fails() {
    let dir = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .current_dir(dir.path())
                .args(args)
                .output()
                .unwrap()
                .status
                .success()
        )
    };
    git(&["init", "--quiet"]);
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@localhost",
        "-c",
        "commit.gpgSign=false",
        "-c",
        "core.hooksPath=/dev/null",
        "commit",
        "--quiet",
        "--allow-empty",
        "-m",
        "fixture",
    ]);
    let native = Native {
        client: Client::new(),
    };
    assert_eq!(native.source_identity(dir.path()).unwrap().len(), 40);
    assert!(
        native
            .harness("unused", dir.path(), "secret")
            .unwrap_err()
            .to_string()
            .contains("unavailable")
    );
    let command = harness_command(
        dir.path(),
        Path::new("/tmp/Cargo.toml"),
        "unused",
        "private",
        false,
    );
    assert!(command.get_args().any(|arg| arg == "generate-lockfile"));
    assert!(!command.get_args().any(|arg| arg == "unused"));
}
