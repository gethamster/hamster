use super::*;
#[test]
fn rejects_public_origin_and_accepts_explicit_loopback() {
    for origin in [
        "http://localhost:8000",
        "http://127.2.3.4:1234",
        "http://[::1]:8000",
    ] {
        assert!(transport::origin(origin).is_ok());
    }
    for origin in [
        "https://example.com",
        "http://10.0.0.1",
        "http://user@localhost",
        "http://localhost/path",
        "http://localhost?secret=x",
        "http://localhost#x",
    ] {
        assert!(transport::origin(origin).is_err());
    }
}
#[test]
fn parser_handles_json_and_sse_without_leaking_bad_data() {
    let value = json!({"jsonrpc":"2.0","id":1,"result":{}});
    let raw = serde_json::to_vec(&value).unwrap();
    assert_eq!(transport::parse(&raw, "application/json").unwrap(), value);
    let raw = format!("event: message\ndata: {value}\n\n");
    assert_eq!(
        transport::parse(raw.as_bytes(), "text/event-stream").unwrap(),
        value
    );
    for raw in ["data: secret-token\n\n", &format!("{raw}{raw}")] {
        let error = transport::parse(raw.as_bytes(), "text/event-stream").unwrap_err();
        assert!(!error.to_string().contains("secret-token"));
    }
}
fn config() -> Value {
    json!({"email":"canary@example.invalid","password":"NeverPrintSecretPass123!","observation_id":"known-observation","other_tenant_marker":"other-observation","source_name":"Signals","start_time":"2026-09-26T00:00:00Z","end_time":"2026-09-27T00:00:00Z"})
}
#[test]
fn config_requires_private_regular_file_and_valid_fields() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("operator.json");
    std::fs::write(&path, config().to_string()).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(load(&path).is_err());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(load(&path).unwrap(), config());
    std::os::unix::fs::symlink(&path, dir.path().join("link")).unwrap();
    assert!(load(&dir.path().join("link")).is_err());
    for (field, value) in [
        ("observation_id", "'; SQL"),
        ("email", "bad"),
        ("start_time", "2027-01-01T00:00:00Z"),
    ] {
        let mut changed = config();
        changed[field] = json!(value);
        std::fs::write(&path, changed.to_string()).unwrap();
        assert!(load(&path).is_err());
    }
    std::fs::write(&path, "{password:secret-token}").unwrap();
    assert!(
        !load(&path)
            .unwrap_err()
            .to_string()
            .contains("secret-token")
    );
}

#[path = "fixture.rs"]
mod fixture;
use fixture::Fixture;
#[test]
fn bootstrap_queries_rotates_and_returns_no_secrets() {
    for sse in [false, true] {
        let fixture = Fixture::new(false, false, sse);
        let result = run_with(&fixture.origin, &config(), true).unwrap();
        assert_eq!(result["status"], "passed");
        assert_eq!(result["key_rotation_verified"], true);
        let state = fixture.state.lock().unwrap();
        assert_eq!(state.writes, vec!["register", "rotate"]);
        let output = result.to_string();
        for secret in ["private-key", "private-cookie", "NeverPrintSecretPass123!"] {
            assert!(!output.contains(secret));
        }
        for call in state.calls.iter().filter(|v| v["method"] == "tools/call") {
            assert!(TOOLS.contains(&call["params"]["name"].as_str().unwrap()));
        }
        let first = state
            .calls
            .iter()
            .find(|v| v["params"]["name"] == "clickstack_search")
            .unwrap();
        assert_eq!(
            first["params"]["arguments"]["where"],
            "id = 'known-observation'"
        );
        assert_eq!(first["params"]["arguments"]["columns"], "id,tenant_id");
        assert_eq!(first["params"]["arguments"]["maxResults"], 10);
    }
}
#[test]
fn existing_login_stays_read_only_and_does_not_follow_redirect() {
    let fixture = Fixture::new(true, false, false);
    let result = run_with(&fixture.origin, &config(), false).unwrap();
    assert_eq!(result["key_rotation_verified"], false);
    assert_eq!(fixture.state.lock().unwrap().writes, vec!["login"]);
}
#[test]
fn empty_installation_requires_bootstrap() {
    let fixture = Fixture::new(false, false, false);
    assert!(run_with(&fixture.origin, &config(), false).is_err());
    assert!(fixture.state.lock().unwrap().writes.is_empty());
}
#[test]
fn cross_tenant_observation_fails_with_redacted_diagnostic() {
    let fixture = Fixture::new(false, true, false);
    let error = run_with(&fixture.origin, &config(), true)
        .unwrap_err()
        .to_string();
    assert!(!error.contains("other-observation"));
    assert!(
        !fixture
            .state
            .lock()
            .unwrap()
            .writes
            .contains(&"rotate".into())
    );
}
#[test]
fn oversized_response_and_invalid_cookies_are_rejected() {
    let fixture = Fixture::new(true, false, false);
    let error = Session::new(&fixture.origin)
        .unwrap()
        .request(Method::GET, "/oversized", None, None)
        .unwrap_err();
    assert!(!error.to_string().contains("never-print"));
    for cookie in [
        "connect.sid=private-cookie; Domain=evil.invalid",
        "connect.sid=private-cookie; Secure",
    ] {
        fixture.state.lock().unwrap().cookie = Some(cookie.into());
        assert!(run_with(&fixture.origin, &config(), false).is_err());
    }
}

#[test]
fn origins_preserve_explicit_default_port_and_reject_empty_userinfo() {
    assert!(transport::origin("http://localhost:80").is_ok());
    assert!(transport::origin("http://@localhost:8000").is_err());
}
#[test]
fn malformed_tool_error_flag_is_rejected() {
    assert!(tool_json(json!({"isError":"true","content":[{"type":"text","text":"{}"}]})).is_err());
}

#[test]
fn session_cannot_send_credentials_to_another_origin() {
    let mut session = Session::new("http://127.0.0.1:1").unwrap();
    assert!(
        session
            .request(Method::GET, "http://example.invalid/", None, Some("secret"))
            .is_err()
    );
    assert!(
        session
            .request(Method::GET, "//example.invalid/", None, Some("secret"))
            .is_err()
    );
    assert!(session.tool("secret", "write_tool", json!({})).is_err());
}
